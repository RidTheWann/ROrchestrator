package cli

import (
	"context"
	"errors"
	"fmt"
	"os"
	"sort"
	"strings"

	"github.com/RidTheWann/ROrchestrator/internal/cache"
	"github.com/RidTheWann/ROrchestrator/internal/index"
	"github.com/RidTheWann/ROrchestrator/internal/orchestrator"
	"github.com/RidTheWann/ROrchestrator/internal/ui"
)

func (a *App) cmdCache(ctx context.Context, args []string) error {
	if len(args) == 0 {
		return usagef("usage: rorch cache <stats|inspect|prune|verify|clear> [options]")
	}
	sub, rest := args[0], args[1:]
	root, cfg, err := a.load(ctx)
	if err != nil {
		return err
	}
	c, err := cache.Open(root, orchestrator.CachePolicy(cfg.Config))
	if err != nil {
		return err
	}

	switch sub {
	case "stats":
		fs := a.newFlags("cache stats", "cache stats [--json]")
		jsonFlag := fs.Bool("json", false, "output machine-readable JSON")
		if _, err := parse(fs, rest); err != nil {
			return err
		}
		if *jsonFlag {
			a.jsonOut = true
		}
		snap := c.Stats()
		pol := c.Policy()
		if a.jsonOut {
			return a.printJSON(map[string]any{
				"dir":    c.Dir(),
				"policy": pol,
				"stats":  snap,
			})
		}
		p := a.out
		p.Title("ROrchestrator Local Cache")
		state := p.Badge("ENABLED")
		if !pol.Enabled {
			state = p.Badge("DISABLED")
		}
		p.Rows([][]string{
			{"Status", state},
			{"Directory", c.Dir()},
			{"Policy", fmt.Sprintf("max %s, max %s entries, TTL %s", formatBytes(pol.MaxBytes), ui.Num(int64(pol.MaxEntries)), pol.TTL)},
			{"Entries", ui.Num(int64(snap.CurrentEntries))},
			{"Storage Size", formatBytes(snap.CurrentSizeBytes)},
			{"Hits", ui.Num(snap.Hits)},
			{"Misses", ui.Num(snap.Misses)},
			{"Hit Rate", formatHitRate(snap)},
			{"Entries Created", ui.Num(snap.EntriesCreated)},
			{"Entries Invalidated", ui.Num(snap.EntriesInvalidated)},
			{"Entries Evicted", ui.Num(snap.EntriesEvicted)},
			{"Corruption Recoveries", ui.Num(snap.CorruptionRecoveries)},
			{"Bytes Read", formatBytes(snap.BytesRead)},
			{"Bytes Written", formatBytes(snap.BytesWritten)},
			{"Bytes Reused", formatBytes(snap.BytesReused)},
			{"Bytes Recomputed", formatBytes(snap.BytesRecomputed)},
			{"Avg Get Latency", fmt.Sprintf("%.1f µs (%s ops)", snap.AvgGetMicros, ui.Num(snap.GetOps))},
			{"Avg Put Latency", fmt.Sprintf("%.1f µs (%s ops)", snap.AvgPutMicros, ui.Num(snap.PutOps))},
		})
		if len(snap.ByArtifact) > 0 {
			p.Println()
			p.Section("By artifact type")
			keys := make([]string, 0, len(snap.ByArtifact))
			for k := range snap.ByArtifact {
				keys = append(keys, string(k))
			}
			sort.Strings(keys)
			rows := [][]string{{p.Bold("ARTIFACT"), p.Bold("HITS"), p.Bold("MISSES"), p.Bold("CREATED"), p.Bold("REUSED")}}
			for _, k := range keys {
				b := snap.ByArtifact[cache.ArtifactType(k)]
				rows = append(rows, []string{k, ui.Num(b.Hits), ui.Num(b.Misses), ui.Num(b.Created), formatBytes(b.BytesReused)})
			}
			p.Rows(rows)
		}
		return nil

	case "inspect":
		fs := a.newFlags("cache inspect", "cache inspect [--artifact TYPE] [--limit N] [--json]")
		artifact := fs.String("artifact", "", "filter by artifact type (file_analysis, project_map, retrieval, output_filter, config_meta)")
		limitN := fs.Int("limit", 50, "maximum number of entries to display (0 = all)")
		jsonFlag := fs.Bool("json", false, "output machine-readable JSON")
		if _, err := parse(fs, rest); err != nil {
			return err
		}
		if *jsonFlag {
			a.jsonOut = true
		}
		if *limitN < 0 {
			return usagef("--limit must not be negative")
		}
		items, err := c.Inspect(cache.InspectOptions{
			ArtifactType: cache.ArtifactType(strings.TrimSpace(*artifact)),
			Limit:        *limitN,
		})
		if err != nil {
			return err
		}
		if a.jsonOut {
			return a.printJSON(map[string]any{
				"dir":     c.Dir(),
				"count":   len(items),
				"entries": items,
			})
		}
		p := a.out
		p.Title("ROrchestrator Cache Entries (metadata only)")
		if len(items) == 0 {
			p.Println("No cached entries found.")
			return nil
		}
		rows := [][]string{{p.Bold("KEY"), p.Bold("TYPE"), p.Bold("GEN"), p.Bold("DEPS"), p.Bold("SIZE"), p.Bold("ACCESSED"), p.Bold("NAMESPACE")}}
		for _, it := range items {
			ns := it.Namespace
			if ns == "" {
				ns = "-"
			}
			status := it.LastAccessedAt.Local().Format("2006-01-02 15:04")
			if it.Expired {
				status += " (expired)"
			}
			rows = append(rows, []string{
				it.ShortKey,
				string(it.ArtifactType),
				fmt.Sprintf("v%d/%s", it.SchemaVersion, it.GeneratorVersion),
				fmt.Sprint(it.DependencyCount),
				formatBytes(it.SizeBytes),
				status,
				ns,
			})
		}
		p.Rows(rows)
		p.Println(p.Dim("  Payload contents are never shown by inspect to avoid exposing source data."))
		return nil

	case "prune":
		fs := a.newFlags("cache prune", "cache prune [--expired-only] [--max-size-mb N] [--json]")
		expiredOnly := fs.Bool("expired-only", false, "only remove expired and corrupt entries without LRU eviction")
		maxMB := fs.Int("max-size-mb", 0, "override maximum cache size in MB for this prune")
		jsonFlag := fs.Bool("json", false, "output machine-readable JSON")
		if _, err := parse(fs, rest); err != nil {
			return err
		}
		if *jsonFlag {
			a.jsonOut = true
		}
		if *maxMB < 0 {
			return usagef("--max-size-mb must not be negative")
		}
		res, err := c.Prune(cache.PruneOptions{
			ExpiredOnly: *expiredOnly,
			MaxBytes:    int64(*maxMB) << 20,
		})
		if err != nil {
			return err
		}
		_ = c.FlushStats()
		if a.jsonOut {
			return a.printJSON(res)
		}
		p := a.out
		p.Title("Cache pruned")
		p.Rows([][]string{
			{"Expired removed", fmt.Sprint(res.ExpiredRemoved)},
			{"Corrupt removed", fmt.Sprint(res.CorruptRemoved)},
			{"LRU evicted", fmt.Sprint(res.EvictedRemoved)},
			{"Space freed", formatBytes(res.BytesFreed)},
			{"Remaining", fmt.Sprintf("%s entries (%s)", ui.Num(int64(res.RemainingCount)), formatBytes(res.RemainingBytes))},
		})
		return nil

	case "verify":
		fs := a.newFlags("cache verify", "cache verify [--json]")
		jsonFlag := fs.Bool("json", false, "output machine-readable JSON")
		if _, err := parse(fs, rest); err != nil {
			return err
		}
		if *jsonFlag {
			a.jsonOut = true
		}
		res, err := c.Verify()
		if err != nil {
			return err
		}
		_ = c.FlushStats()
		if a.jsonOut {
			return a.printJSON(res)
		}
		p := a.out
		p.Title("Cache verified")
		p.Rows([][]string{
			{"Entries checked", ui.Num(int64(res.Checked))},
			{"Corrupt removed", fmt.Sprint(res.CorruptRemoved)},
			{"Space freed", formatBytes(res.BytesFreed)},
		})
		if res.CorruptRemoved == 0 {
			p.Println(p.Dim("  Every entry passed its structure and SHA-256 check."))
		}
		return nil

	case "clear":
		fs := a.newFlags("cache clear", "cache clear [--include-index] [--yes] [--json]")
		includeIndex := fs.Bool("include-index", false, "also remove .rorch/index.json (preserved by default)")
		yes := fs.Bool("yes", false, "confirm clearing cache without interactive prompt")
		resetStats := fs.Bool("reset-stats", false, "also reset cumulative local cache statistics")
		jsonFlag := fs.Bool("json", false, "output machine-readable JSON")
		if _, err := parse(fs, rest); err != nil {
			return err
		}
		if *jsonFlag {
			a.jsonOut = true
		}
		confirmed := *yes
		if !confirmed {
			target := "local artifact cache"
			if *includeIndex {
				target = "local artifact cache and project index (.rorch/index.json)"
			}
			if confirmInteractive(a, a.out.Yellow("This will clear the "+target+".")) {
				confirmed = true
			}
		}
		if !confirmed {
			return fmt.Errorf("%w: clearing cache requires confirmation; re-run interactively or pass --yes", orchestrator.ErrNeedsConfirmation)
		}
		res, err := c.Clear(cache.ClearOptions{ResetStats: *resetStats})
		if err != nil {
			return err
		}
		if !*resetStats {
			_ = c.FlushStats()
		}
		indexRemoved := false
		if *includeIndex {
			if err := os.Remove(index.Path(root)); err == nil {
				indexRemoved = true
			} else if !errors.Is(err, os.ErrNotExist) {
				return fmt.Errorf("remove project index: %w", err)
			}
		}
		if a.jsonOut {
			return a.printJSON(map[string]any{
				"entries_removed": res.EntriesRemoved,
				"bytes_freed":     res.BytesFreed,
				"index_removed":   indexRemoved,
				"stats_reset":     *resetStats,
			})
		}
		p := a.out
		p.Title("Cache cleared")
		rows := [][]string{
			{"Entries removed", ui.Num(int64(res.EntriesRemoved))},
			{"Space freed", formatBytes(res.BytesFreed)},
			{"Project index", indexStatusLabel(*includeIndex, indexRemoved)},
		}
		p.Rows(rows)
		return nil
	}
	return usagef("unknown cache subcommand %q (stats | inspect | prune | verify | clear)", sub)
}

func indexStatusLabel(requested, removed bool) string {
	if !requested {
		return "preserved (pass --include-index to also remove)"
	}
	if removed {
		return "removed"
	}
	return "not present"
}

func formatBytes(n int64) string {
	if n < 0 {
		n = 0
	}
	const (
		kb = 1024
		mb = 1024 * kb
		gb = 1024 * mb
	)
	switch {
	case n >= gb:
		return fmt.Sprintf("%.2f GiB", float64(n)/float64(gb))
	case n >= mb:
		return fmt.Sprintf("%.2f MiB", float64(n)/float64(mb))
	case n >= kb:
		return fmt.Sprintf("%.1f KiB", float64(n)/float64(kb))
	default:
		return fmt.Sprintf("%d B", n)
	}
}

func formatHitRate(s cache.Snapshot) string {
	if s.Hits+s.Misses == 0 {
		return "-"
	}
	return fmt.Sprintf("%.1f%%", s.HitRate()*100)
}

func formatCacheMetric(val int64, reported bool) string {
	if !reported {
		return "NOT REPORTED"
	}
	return ui.Num(val) + " tokens"
}
