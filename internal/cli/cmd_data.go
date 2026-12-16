package cli

import (
	"context"
	"fmt"
	"os"
	"sort"
	"strings"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/account"
	"github.com/RidTheWann/ROrchestrator/internal/cache"
	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/memory"
	"github.com/RidTheWann/ROrchestrator/internal/metrics"
	"github.com/RidTheWann/ROrchestrator/internal/orchestrator"
	"github.com/RidTheWann/ROrchestrator/internal/quota"
	"github.com/RidTheWann/ROrchestrator/internal/retrieval"
	"github.com/RidTheWann/ROrchestrator/internal/router"
	"github.com/RidTheWann/ROrchestrator/internal/ui"
)

func (a *App) cmdContext(ctx context.Context, args []string) error {
	if len(args) == 0 {
		return usagef("usage: rorch context inspect | rorch context explain \"<task>\"")
	}
	sub, rest := args[0], args[1:]
	root, cfg, err := a.load(ctx)
	if err != nil {
		return err
	}
	eng := a.newEngine(ctx, root, cfg.Config, nil)
	switch sub {
	case "inspect":
		fs := a.newFlags("context inspect", "context inspect [--files]")
		files := fs.Bool("files", false, "list every indexed file")
		if _, err := parse(fs, rest); err != nil {
			return err
		}
		idx, st, err := eng.LoadIndex(ctx)
		if err != nil {
			return err
		}
		if a.jsonOut {
			out := map[string]any{"root": root, "updated_at": idx.UpdatedAt, "stats": st, "excluded": idx.Excluded, "map": idx.Map}
			if *files {
				out["files"] = idx.SortedPaths()
			}
			return a.printJSON(out)
		}
		a.out.Title("Project context")
		a.out.Rows([][]string{
			{"Root", root}, {"Indexed files", fmt.Sprint(st.Total)},
			{"Index update", fmt.Sprintf("%d new, %d updated, %d removed, %d reused in %s", st.Added, st.Updated, st.Removed, st.Reused, st.Duration.Round(time.Millisecond))},
			{"Project size", fmt.Sprintf("≈%s tokens (estimate)", ui.Num(int64(idx.Map.TotalTokens)))},
		})
		if len(idx.Excluded) > 0 {
			var ex []string
			for k, v := range idx.Excluded {
				ex = append(ex, fmt.Sprintf("%s: %d", k, v))
			}
			sort.Strings(ex)
			a.out.Rows([][]string{{"Excluded", strings.Join(ex, ", ")}})
		}
		a.out.Println()
		a.out.Println(idx.Map.Summary(0))
		if len(idx.Map.Interfaces) > 0 {
			a.out.Println("Interfaces: " + strings.Join(limit(idx.Map.Interfaces, 15), ", "))
		}
		if len(idx.Map.ModuleGraph) > 0 {
			a.out.Println()
			a.out.Section("Module graph")
			var keys []string
			for k := range idx.Map.ModuleGraph {
				keys = append(keys, k)
			}
			sort.Strings(keys)
			for _, k := range limit(keys, 30) {
				a.out.Println(fmt.Sprintf("  %s → %s", k, strings.Join(idx.Map.ModuleGraph[k], ", ")))
			}
		}
		if *files {
			a.out.Println()
			for _, p := range idx.SortedPaths() {
				f := idx.Files[p]
				a.out.Println(fmt.Sprintf("  %-60s %-12s %6d lines  ≈%d tok", p, f.Lang, f.Lines, f.Tokens))
			}
		}
		return nil
	case "explain":
		fs := a.newFlags("context explain", `context explain "<task>"`)
		pos, err := parse(fs, rest)
		if err != nil {
			return err
		}
		task := strings.TrimSpace(strings.Join(pos, " "))
		if task == "" {
			return usagef("usage: rorch context explain \"<task>\"")
		}
		idx, _, err := eng.LoadIndex(ctx)
		if err != nil {
			return err
		}
		cl := router.Classify(task, 0)
		sel, _ := retrieval.RetrieveCached(idx, retrieval.Query{Task: task, BudgetTokens: cfg.Context.BudgetTokens, MaxFiles: cfg.Context.MaxFiles,
			FullFileMaxTokens: cfg.Context.FullFileMaxTokens, DetectInjection: cfg.Security.DetectInjection}, eng.Cache)
		if eng.Cache != nil {
			_ = eng.Cache.FlushStats()
		}
		if a.jsonOut {
			for i := range sel.Files {
				for j := range sel.Files[i].Chunks {
					sel.Files[i].Chunks[j].Content = ""
				}
			}
			return a.printJSON(map[string]any{"classification": cl, "selection": sel})
		}
		a.out.Title("Why these files?")
		a.out.Println(a.out.Dim("Query terms: " + strings.Join(sel.QueryTerms, ", ")))
		a.out.Println()
		rep := &orchestrator.RunReport{Selection: sel}
		a.printSelection(rep)
		a.out.Println()
		a.out.Println(a.out.Dim("Modes: full = whole file, excerpt = outline + relevant line ranges, reference = listed only (budget exhausted)."))
		return nil
	}
	return usagef("unknown context subcommand %q (inspect | explain)", sub)
}

func (a *App) cmdStats(ctx context.Context, args []string) error {
	fs := a.newFlags("stats", "stats [--savings] [--cache] [--accounts] [--account ID] [--provider P] [--quota] [--since 7d] [--json]")
	savings := fs.Bool("savings", false, "show measured provider usage and local optimization estimates separately")
	cacheFlag := fs.Bool("cache", false, "show local cache and provider-reported cache intelligence separately")
	accountsFlag := fs.Bool("accounts", false, "break usage down per provider account")
	accountFilter := fs.String("account", "", "only this account (\"native\" = the native login without an account)")
	providerFilter := fs.String("provider", "", "only this provider: claude | antigravity")
	quotaFlag := fs.Bool("quota", false, "show cached plan quota next to the per-account usage")
	since := fs.String("since", "", "only include records newer than this duration (e.g. 24h, 7d)")
	jsonFlag := fs.Bool("json", false, "output machine-readable JSON")
	if _, err := parse(fs, args); err != nil {
		return err
	}
	if *jsonFlag {
		a.jsonOut = true
	}
	root, cfg, err := a.load(ctx)
	if err != nil {
		return err
	}
	var from time.Time
	if *since != "" {
		d, err := parseSince(*since)
		if err != nil {
			return usagef("invalid --since: %v", err)
		}
		from = time.Now().Add(-d)
	}
	recs, err := metrics.Load(root)
	if err != nil {
		return err
	}
	if *cacheFlag {
		return a.printCacheStats(root, cfg, recs, from)
	}
	if *providerFilter == "agy" {
		*providerFilter = "antigravity"
	}
	if *providerFilter != "" && *providerFilter != "claude" && *providerFilter != "antigravity" {
		return usagef("--provider must be claude or antigravity")
	}
	if *accountsFlag || *accountFilter != "" || *providerFilter != "" || *quotaFlag {
		return a.printAccountStats(ctx, cfg, recs, from, *providerFilter, *accountFilter, *quotaFlag)
	}
	s := metrics.Aggregate(recs, from)
	if a.jsonOut {
		return a.printJSON(s)
	}
	p := a.out
	p.Title("ROrchestrator usage")
	if s.Invocations == 0 {
		p.Println("No recorded agent invocations yet.")
		return nil
	}
	p.Rows([][]string{{"Runs", fmt.Sprint(s.Runs)}, {"Agent invocations", fmt.Sprint(s.Invocations)}})
	p.Println()
	p.Section("Reported by provider CLIs (measured)")
	rows := [][]string{{p.Bold("PROVIDER"), p.Bold("CALLS"), p.Bold("WITH USAGE"), p.Bold("INPUT"), p.Bold("OUTPUT"), p.Bold("CACHE READ"), p.Bold("CACHE WRITE"), p.Bold("COST")}}
	for _, ps := range append(s.Providers, s.Total) {
		cost := "-"
		if ps.Reported.CostReported {
			cost = fmt.Sprintf("$%.4f", ps.Reported.CostUSD)
		}
		in, out, cr, cw := "-", "-", "-", "-"
		if ps.Reported.Reported {
			in, out = ui.Num(ps.Reported.InputTokens), ui.Num(ps.Reported.OutputTokens)
			if ps.Reported.CacheReadReported {
				cr = ui.Num(ps.Reported.CacheReadTokens)
			} else {
				cr = "NOT REPORTED"
			}
			if ps.Reported.CacheWriteReported {
				cw = ui.Num(ps.Reported.CacheWriteTokens)
			} else {
				cw = "NOT REPORTED"
			}
		}
		rows = append(rows, []string{ps.Provider, fmt.Sprint(ps.Invocations), fmt.Sprint(ps.ReportedCalls), in, out, cr, cw, cost})
	}
	p.Rows(rows)
	p.Println(p.Dim("  Costs and cache metrics are shown only when a CLI reports them; subscription usage cannot be derived from token counts."))
	if !*savings {
		p.Println()
		p.Println(p.Dim("Run `rorch stats --savings` for local estimates or `rorch stats --cache` for cache intelligence."))
		return nil
	}
	e := s.Total.Estimated
	withheld := e.CandidateTokens - e.ContextTokens - e.DedupRemovedTokens - e.CompressionSavedTokens
	if withheld < 0 {
		withheld = 0
	}
	p.Println()
	p.Section("Locally measured (non-billing)")
	p.Rows([][]string{
		{"Local cache hits / misses", fmt.Sprintf("%s / %s", ui.Num(s.Total.Local.LocalCacheHits), ui.Num(s.Total.Local.LocalCacheMisses))},
		{"Bytes reused / recomputed", fmt.Sprintf("%s / %s", formatBytes(s.Total.Local.BytesReused), formatBytes(s.Total.Local.BytesRecomputed))},
		{"Sessions reused", ui.Num(int64(s.Total.Local.SessionReused))},
		{"Context chunks deduplicated", ui.Num(int64(s.ChunksDeduped))},
	})
	p.Println()
	p.Section("Local estimates (heuristic token counts, not billing data)")
	p.Rows([][]string{
		{"Prompt tokens sent", "≈" + ui.Num(int64(e.PromptTokens))},
		{"  of which retrieved context", "≈" + ui.Num(int64(e.ContextTokens))},
		{"Relevant files, if sent whole", "≈" + ui.Num(int64(e.CandidateTokens))},
		{"Withheld by targeted selection", "≈" + ui.Num(int64(withheld)) + "  (agents may still read these files themselves)"},
		{"Removed by deduplication", "≈" + ui.Num(int64(e.DedupRemovedTokens)) + fmt.Sprintf("  (%d chunks)", s.ChunksDeduped)},
		{"Removed by compression", "≈" + ui.Num(int64(e.CompressionSavedTokens))},
		{"Command output filtered", "≈" + ui.Num(int64(e.OutputFilteredTokens))},
	})
	p.Println(p.Dim("  These are local estimates of prompt size; they are not guaranteed savings and are not provider measurements."))
	return nil
}

func (a *App) printCacheStats(root string, cfg *config.Loaded, recs []metrics.Record, since time.Time) error {
	var localSnap cache.Snapshot
	if c, err := cache.Open(root, orchestrator.CachePolicy(cfg.Config)); err == nil {
		localSnap = c.Stats()
	}
	rep := metrics.AggregateCache(recs, localSnap, since)
	if a.jsonOut {
		return a.printJSON(rep)
	}
	p := a.out
	p.Title("ROrchestrator Cache Intelligence")

	p.Section("Local Cache (locally measured)")
	p.Rows([][]string{
		{"Hits", ui.Num(rep.LocalCache.Hits)},
		{"Misses", ui.Num(rep.LocalCache.Misses)},
		{"Hit Rate", formatHitRate(rep.LocalCache)},
		{"Entries", ui.Num(int64(rep.LocalCache.CurrentEntries))},
		{"Storage Size", formatBytes(rep.LocalCache.CurrentSizeBytes)},
		{"Bytes Reused", formatBytes(rep.LocalCache.BytesReused)},
		{"Bytes Recomputed", formatBytes(rep.LocalCache.BytesRecomputed)},
		{"Invalidated / Evicted", fmt.Sprintf("%s / %s", ui.Num(rep.LocalCache.EntriesInvalidated), ui.Num(rep.LocalCache.EntriesEvicted))},
		{"Corruption Recoveries", ui.Num(rep.LocalCache.CorruptionRecoveries)},
	})

	p.Println()
	p.Section("Provider Cache (reported by native CLIs)")
	claudeStats := rep.ProviderCache["claude"]
	agyStats := rep.ProviderCache["antigravity"]
	p.Rows([][]string{
		{"Claude Cache Reads", formatCacheMetric(claudeStats.CacheReadTokens, claudeStats.CacheReadReported)},
		{"Claude Cache Writes", formatCacheMetric(claudeStats.CacheWriteTokens, claudeStats.CacheWriteReported)},
		{"Antigravity Cache Reads", formatCacheMetric(agyStats.CacheReadTokens, agyStats.CacheReadReported)},
		{"Antigravity Cache Writes", formatCacheMetric(agyStats.CacheWriteTokens, agyStats.CacheWriteReported)},
	})
	p.Println(p.Dim("  Provider cache state is controlled solely by each provider CLI. Unavailable metrics display NOT REPORTED."))

	p.Println()
	p.Section("Session & Deduplication (locally measured)")
	p.Rows([][]string{
		{"Sessions Reused", ui.Num(int64(rep.LocalMeasured.SessionReused))},
		{"Context Chunks Retrieved", ui.Num(int64(rep.LocalMeasured.ContextRetrievedChunks))},
		{"Context Chunks Deduplicated", ui.Num(int64(rep.LocalMeasured.ContextDeduplicatedChunks))},
	})

	p.Println()
	p.Section("Estimated Reductions (heuristic, not provider billing)")
	p.Rows([][]string{
		{"Estimated Token Reduction", "≈" + ui.Num(int64(rep.Estimated.EstimatedTokenReduction))},
		{"Estimated Redundant Context Avoided", "≈" + ui.Num(int64(rep.Estimated.EstimatedRedundantContext))},
		{"Estimated Local Processing Avoided", formatBytes(rep.Estimated.EstimatedLocalBytesAvoided)},
	})
	return nil
}

func parseSince(s string) (time.Duration, error) {
	if strings.HasSuffix(s, "d") {
		var n int
		if _, err := fmt.Sscanf(strings.TrimSuffix(s, "d"), "%d", &n); err != nil || n <= 0 {
			return 0, fmt.Errorf("bad day count %q", s)
		}
		return time.Duration(n) * 24 * time.Hour, nil
	}
	return time.ParseDuration(s)
}

func (a *App) cmdConfig(ctx context.Context, args []string) error {
	sub := "show"
	if len(args) > 0 {
		sub, args = args[0], args[1:]
	}
	root, err := a.projectRoot(ctx)
	if err != nil {
		return err
	}
	switch sub {
	case "show":
		cfg, err := config.Load(root)
		if err != nil {
			return err
		}
		if a.jsonOut {
			return a.printJSON(cfg.Config)
		}
		b, err := config.Encode(cfg.Config)
		if err != nil {
			return err
		}
		fmt.Fprintf(a.Stdout, "# effective configuration (user: %s, project: %s)\n", existsLabel(cfg.UserPath), existsLabel(cfg.ProjectPath))
		for _, w := range cfg.Warnings {
			fmt.Fprintln(a.Stdout, "# warning: "+w)
		}
		_, err = a.Stdout.Write(b)
		return err
	case "path":
		up, err := config.UserConfigPath()
		if err != nil {
			return err
		}
		fmt.Fprintf(a.Stdout, "user:    %s\nproject: %s\n", up, config.ProjectConfigPath(root))
		return nil
	case "get":
		if len(args) != 1 {
			return usagef("usage: rorch config get <section.key>")
		}
		cfg, err := config.Load(root)
		if err != nil {
			return err
		}
		for _, w := range cfg.Warnings {
			fmt.Fprintln(a.Stderr, "warning: "+w) // stderr keeps stdout a clean value
		}
		v, err := config.GetKey(cfg.Config, args[0])
		if err != nil {
			return err
		}
		if a.jsonOut {
			return a.printJSON(v)
		}
		fmt.Fprintln(a.Stdout, v)
		return nil
	case "set":
		fs := a.newFlags("config set", "config set <section.key> <value> [--project]")
		project := fs.Bool("project", false, "write to the project config instead of the user config")
		pos, err := parse(fs, args)
		if err != nil {
			return err
		}
		if len(pos) != 2 {
			return usagef("usage: rorch config set <section.key> <value> [--project]")
		}
		path, err := config.UserConfigPath()
		if err != nil {
			return err
		}
		if !*project {
			if err := config.SetKey(path, pos[0], config.ParseValue(pos[1])); err != nil {
				return err
			}
			fmt.Fprintf(a.Stdout, "set %s in %s\n", pos[0], path)
			return nil
		}
		// Re-trust the project config only when it is new or was already
		// trusted: trusting a pre-existing untrusted file here would approve
		// restricted settings (commands, permissions) nobody reviewed.
		path = config.ProjectConfigPath(root)
		trusted, err := config.SetProjectKey(root, pos[0], config.ParseValue(pos[1]))
		if err != nil {
			return err
		}
		fmt.Fprintf(a.Stdout, "set %s in %s\n", pos[0], path)
		if !trusted {
			msg := fmt.Sprintf("warning: %s was not trusted before this change and is still not trusted; security-relevant settings in it are ignored", path)
			if !config.ProjectKeyAllowedUntrusted(pos[0]) {
				msg += fmt.Sprintf(", including %s", pos[0])
			}
			fmt.Fprintln(a.Stderr, msg+". Review the whole file, then run `rorch config trust`.")
		}
		return nil
	case "trust":
		if _, err := os.Stat(config.ProjectConfigPath(root)); err != nil {
			return fmt.Errorf("no project config at %s", config.ProjectConfigPath(root))
		}
		if err := config.Trust(root); err != nil {
			return err
		}
		fmt.Fprintf(a.Stdout, "trusted %s (any later edit revokes trust)\n", config.ProjectConfigPath(root))
		return nil
	}
	return usagef("unknown config subcommand %q (show | path | get | set | trust)", sub)
}

func existsLabel(p string) string {
	if p == "" {
		return "none"
	}
	if _, err := os.Stat(p); err != nil {
		return p + " (absent)"
	}
	return p
}

func (a *App) cmdMemory(ctx context.Context, args []string) error {
	sub := "list"
	if len(args) > 0 {
		sub, args = args[0], args[1:]
	}
	root, _, err := a.load(ctx)
	if err != nil {
		return err
	}
	m, err := memory.Load(root)
	if err != nil {
		return err
	}
	switch sub {
	case "list":
		if a.jsonOut {
			return a.printJSON(m.Items)
		}
		if len(m.Items) == 0 {
			a.out.Println("Project memory is empty. Add decisions with `rorch memory add --decision \"...\"`.")
			return nil
		}
		for _, it := range m.Items {
			label := it.Kind
			if it.Summary {
				label += ", summary"
			}
			a.out.Println(fmt.Sprintf("%s [%s] %s %s", it.ID, label, it.Text, a.out.Dim(it.Source)))
		}
		return nil
	case "add":
		fs := a.newFlags("memory add", `memory add [--decision] "text"`)
		decision := fs.Bool("decision", false, "record an architecture decision (weighted higher in retrieval)")
		source := fs.String("source", "", "source reference, e.g. docs/adr/001.md")
		pos, err := parse(fs, args)
		if err != nil {
			return err
		}
		text := strings.TrimSpace(strings.Join(pos, " "))
		if text == "" {
			return usagef("memory text is empty")
		}
		kind := memory.KindNote
		if *decision {
			kind = memory.KindDecision
		}
		it := m.Add(kind, text, *source, false)
		if err := m.Save(); err != nil {
			return err
		}
		fmt.Fprintln(a.Stdout, "added", it.ID)
		return nil
	case "remove", "rm":
		if len(args) != 1 {
			return usagef("usage: rorch memory remove <id>")
		}
		if !m.Remove(args[0]) {
			return fmt.Errorf("memory item %s not found", args[0])
		}
		return m.Save()
	}
	return usagef("unknown memory subcommand %q (list | add | remove)", sub)
}

// accountStatsView is the JSON form of `stats --accounts`.
type accountStatsView struct {
	Accounts []metrics.AccountSummary `json:"accounts"`
	Quota    []quota.AccountQuota     `json:"quota,omitempty"`
	Note     string                   `json:"note"`
}

func (a *App) printAccountStats(ctx context.Context, cfg *config.Loaded, recs []metrics.Record, from time.Time, providerFilter, accountFilter string, withQuota bool) error {
	filter := accountFilter
	if filter == "native" {
		filter = ""
	}
	sums := metrics.AggregateAccounts(recs, from, providerFilter, filter)
	if accountFilter == "native" {
		var keep []metrics.AccountSummary
		for _, s := range sums {
			if s.AccountID == "" {
				keep = append(keep, s)
			}
		}
		sums = keep
	}
	note := "Token counts are reported by the provider CLIs per invocation. Subscription quota cannot be derived from them; see `quota`."
	var views []quota.AccountQuota
	if withQuota {
		var reg *account.Registry
		if cfg.Accounts.Enabled {
			if r, _, err := account.OpenDefault(); err == nil {
				reg = r
			}
		}
		m := orchestrator.NewQuotaManager(cfg.Config, reg)
		for _, t := range quota.Targets(reg, providerFilter, true) {
			if accountFilter != "" && accountFilter != "native" && (t.Account == nil || t.Account.ID != accountFilter) {
				continue
			}
			views = append(views, m.Cached(t))
		}
	}
	if a.jsonOut {
		if sums == nil {
			sums = []metrics.AccountSummary{}
		}
		return a.printJSON(accountStatsView{Accounts: sums, Quota: views, Note: note})
	}
	p := a.out
	p.Title("Usage by account")
	if len(sums) == 0 {
		p.Println("No recorded agent invocations match.")
	} else {
		rows := [][]string{{p.Bold("PROVIDER"), p.Bold("ACCOUNT"), p.Bold("CALLS"), p.Bold("OK"), p.Bold("ERRORS"), p.Bold("RESUMED"), p.Bold("INPUT"), p.Bold("OUTPUT"), p.Bold("COST"), p.Bold("LAST USED")}}
		for _, s := range sums {
			acc := s.AccountID
			if acc == "" {
				acc = "native login"
			}
			in, out, cost := "-", "-", "-"
			if s.Reported.Reported {
				in, out = ui.Num(s.Reported.InputTokens), ui.Num(s.Reported.OutputTokens)
			}
			if s.Reported.CostReported {
				cost = fmt.Sprintf("$%.4f", s.Reported.CostUSD)
			}
			rows = append(rows, []string{s.Provider, acc, fmt.Sprint(s.Invocations), fmt.Sprint(s.Successes), fmt.Sprint(s.Errors),
				fmt.Sprint(s.SessionReuses), in, out, cost, s.LastUsed.Local().Format("Jan 02 15:04")})
		}
		p.Rows(rows)
	}
	p.Println(p.Dim("  " + note))
	if withQuota {
		p.Println()
		p.Section("Plan quota (cached; run `quota --refresh` to update)")
		rows := [][]string{}
		for _, v := range views {
			label := v.AccountID
			if label == "" {
				label = "native login"
			}
			rows = append(rows, []string{v.Provider, label, quota.StatusSegment(v)})
		}
		p.Rows(rows)
	}
	return nil
}
