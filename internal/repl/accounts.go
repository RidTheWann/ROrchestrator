package repl

import (
	"context"
	"fmt"
	"strings"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/account"
	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/modelview"
	"github.com/RidTheWann/ROrchestrator/internal/orchestrator"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/provider/antigravity"
	"github.com/RidTheWann/ROrchestrator/internal/quota"
)

// selectedAccount returns the account a new conversation of providerName
// would use in this interactive session (nil = native login).
func (r *REPL) selectedAccount(providerName string) *account.Account {
	a, _, err := r.engine.SelectAccount(orchestrator.RunOptions{ProviderAccounts: r.providerAccounts}, providerName)
	if err != nil {
		return nil
	}
	return a
}

// sessionKey is the execution identity key of a provider in this session.
func (r *REPL) sessionKey(providerName string) string {
	id := ""
	if a := r.selectedAccount(providerName); a != nil {
		id = a.ID
	}
	return account.IdentityKey(providerName, id)
}

func authWord(s provider.AuthState) string {
	if s == provider.AuthMissing {
		return "NOT AUTHENTICATED"
	}
	return s.Label()
}

// cmdAccount implements /account [list|use <id>|status [<id>]|default <id>].
func (r *REPL) cmdAccount(ctx context.Context, args []string) {
	// Account commands can change sign-in state: ask the CLIs again next time.
	r.engine.ForgetAuth()
	reg := r.engine.Accounts
	if reg == nil {
		r.out.Warn("accounts are disabled ([accounts] enabled = false) or the registry could not be opened")
		return
	}
	sub := "show"
	if len(args) > 0 {
		sub = strings.ToLower(args[0])
	}
	switch sub {
	case "show":
		r.out.Section("Accounts in this session")
		rows := [][]string{}
		for _, prov := range []string{account.ProviderClaude, account.ProviderAntigravity} {
			a := r.selectedAccount(prov)
			val := "native login (no registered account)"
			if a != nil {
				val = a.Label()
				if a.PlanLabel != "" {
					val += " · " + a.PlanLabel
				}
				val += " · " + authWord(a.State())
			}
			if prov == account.ProviderAntigravity {
				val += " · single native account"
			}
			rows = append(rows, []string{prov, val})
		}
		r.out.Rows(rows)
		r.out.Println(r.out.Dim("  /account list · /account use <id> · /account status [<id>] · /account default <id>"))
		r.out.Println()
	case "list", "ls":
		r.listAccounts(ctx, false)
	case "status":
		if len(args) > 1 {
			a, err := reg.Get(args[1])
			if err != nil {
				r.out.Error(err.Error())
				return
			}
			st := r.engine.Checker().Check(ctx, a)
			_ = reg.RecordStatus(a.ID, st)
			line := fmt.Sprintf("%s: %s", a.ID, authWord(st.State))
			if st.Detail != "" {
				line += " — " + st.Detail
			}
			r.out.Println(line)
			return
		}
		r.listAccounts(ctx, true)
	case "use":
		if len(args) < 2 {
			r.out.Error("usage: /account use <id>")
			return
		}
		a, err := reg.Get(args[1])
		if err != nil {
			r.out.Error(err.Error())
			return
		}
		if !a.Enabled {
			r.out.Error(fmt.Sprintf("account %s is disabled (enable it with `RO accounts enable %s`)", a.ID, a.ID))
			return
		}
		prev := r.sessionKey(a.Provider)
		r.providerAccounts[a.Provider] = a.ID
		r.out.Println(fmt.Sprintf("Using account %s for new %s conversations in this interactive session.", a.Label(), a.Provider))
		if prev != account.IdentityKey(a.Provider, a.ID) && r.activeSessions[prev] != "" {
			// Conversations stay with the account that started them.
			r.out.Println(r.out.Dim("  The current conversation stays with " + prev + "; the next task starts a new conversation on " + a.ID + "."))
		}
		if a.State().Blocking() {
			r.out.Warn(fmt.Sprintf("account %s is %s — sign in with `RO accounts login %s`", a.ID, authWord(a.State()), a.ID))
		}
	case "default":
		if len(args) < 2 {
			r.out.Error("usage: /account default <id>")
			return
		}
		a, err := reg.SetDefault(args[1])
		if err != nil {
			r.out.Error(err.Error())
			return
		}
		r.out.Println(fmt.Sprintf("%s is now the default %s account.", a.ID, a.Provider))
	default:
		r.out.Error("usage: /account [list|use <id>|status [<id>]|default <id>]")
	}
}

// listAccounts prints the registered accounts; with check, it verifies
// authentication now with the native CLIs.
func (r *REPL) listAccounts(ctx context.Context, check bool) {
	reg := r.engine.Accounts
	accs := reg.List()
	if check && len(accs) > 0 {
		r.engine.Checker().CheckAll(ctx, accs) // records each status in the registry
		accs = reg.List()
	}
	r.out.Section("Registered accounts")
	if len(accs) == 0 {
		r.out.Println("  No accounts registered — conversations use each CLI's own login.")
		r.out.Println(r.out.Dim("  Add one with `RO accounts add claude` (Claude Code supports several accounts)."))
	}
	rows := [][]string{}
	for _, a := range accs {
		marks := []string{}
		if reg.DefaultID(a.Provider) == a.ID {
			marks = append(marks, "default")
		}
		if r.providerAccounts[a.Provider] == a.ID {
			marks = append(marks, "in use")
		}
		if !a.Enabled {
			marks = append(marks, "disabled")
		}
		val := fmt.Sprintf("%s · %s", a.Provider, authWord(a.State()))
		if a.PlanLabel != "" {
			val += " · " + a.PlanLabel
		}
		if len(marks) > 0 {
			val += " [" + strings.Join(marks, ", ") + "]"
		}
		rows = append(rows, []string{a.ID, val})
	}
	r.out.Rows(rows)
	r.antigravityPanel(ctx, check)
	r.out.Println()
}

// antigravityPanel prints the single-native-account Antigravity summary.
func (r *REPL) antigravityPanel(ctx context.Context, fresh bool) {
	path := r.cfg.ProviderConfig("antigravity").Path
	inst, err := antigravity.New(path).Detect(ctx)
	info := quota.AntigravityInfo{Installed: err == nil, Version: inst.Version, Auth: provider.AuthUnknown}
	prof := account.AntigravityProfile(r.engine.Accounts)
	if info.Installed {
		if fresh || prof.LastStatus == nil {
			st := (&account.Checker{AgyPath: path}).Check(ctx, prof)
			info.Auth, info.LastChecked = st.State, st.CheckedAt
		} else {
			info.Auth, info.LastChecked = prof.LastStatus.State, prof.LastStatus.CheckedAt
		}
	}
	if r.engine.Quota != nil {
		v := r.engine.Quota.Cached(quota.Target{Provider: account.ProviderAntigravity, Account: r.selectedAccount(account.ProviderAntigravity)})
		info.Quota = &v
	}
	r.out.Println()
	for _, l := range quota.AntigravityPanel(r.out, info, r.editor.Width()) {
		r.out.Println(l)
	}
}

// cmdQuota implements /quota and /usage [refresh].
func (r *REPL) cmdQuota(ctx context.Context, args []string) {
	if r.engine.Quota == nil {
		r.out.Println("Quota: N/A (quota tracking unavailable)")
		return
	}
	force := len(args) > 0 && (args[0] == "refresh" || args[0] == "--refresh")
	targets := quota.Targets(r.engine.Accounts, "", false)
	views := make([]quota.AccountQuota, len(targets))
	var poll []quota.Target
	var idx []int
	for i, t := range targets {
		views[i] = r.engine.Quota.Cached(t)
		if t.Provider != account.ProviderAntigravity || !r.cfg.Accounts.Quota.Enabled {
			continue
		}
		stale := len(views[i].Snapshots) == 0
		for _, s := range views[i].Snapshots {
			stale = stale || s.Stale
		}
		if force || stale {
			poll, idx = append(poll, t), append(idx, i)
		}
	}
	if len(poll) > 0 {
		for j, v := range r.engine.Quota.Refresh(ctx, poll) {
			views[idx[j]] = v
		}
	}
	for _, l := range quota.Dashboard(r.out, views, r.editor.Width(), time.Now(), r.out.Dim("/quota refresh queries `agy usage --json` now")) {
		r.out.Println(l)
	}
	r.out.Println()
}

// cmdEffort implements /effort [auto|low|medium|high|xhigh|max|default].
func (r *REPL) cmdEffort(args []string) {
	if len(args) == 0 {
		cur := "auto (per task)"
		switch {
		case r.effortOverride != "":
			cur = r.effortOverride + " (interactive override)"
		case !r.cfg.Router.EffortAuto(r.routingMode()):
			cur = "not sent (routing " + r.routingMode() + ")"
		}
		r.out.Section("Thinking effort")
		r.out.Rows([][]string{{"Effort", cur}, {"Default", r.cfg.Router.ThinkingEffort.Default}})
		r.out.Println(r.out.Dim("  Change with: /effort auto | /effort low|medium|high|xhigh|max"))
		r.out.Println(r.out.Dim("  A level the model does not support is lowered to the nearest supported one."))
		r.out.Println()
		return
	}
	v := strings.ToLower(args[0])
	switch {
	case v == "auto" || v == "default" || v == "reset":
		r.effortOverride = ""
		if !r.cfg.Router.EffortAuto(r.routingMode()) {
			r.routing = r.combineRouting(r.cfg.Router.ModelAuto(r.routingMode()), true)
		}
		r.out.Println("Thinking effort is chosen automatically per task (routing " + strings.ToUpper(r.routingMode()) + ").")
	case config.ValidEffort(v):
		r.effortOverride = v
		r.out.Println(fmt.Sprintf("Thinking effort set to %s for this interactive session.", v))
	default:
		r.out.Error("usage: /effort auto | low | medium | high | xhigh | max")
	}
}

// cmdRouting implements /routing [manual|auto|model-auto|effort-auto].
func (r *REPL) cmdRouting(args []string) {
	if len(args) == 0 {
		r.out.Println("Routing: " + strings.ToUpper(r.routingMode()) + r.out.Dim("  (/routing manual|auto|model-auto|effort-auto)"))
		return
	}
	if !orchestrator.ValidRoutingMode(strings.ToLower(args[0])) {
		r.out.Error("usage: /routing manual | auto | model-auto | effort-auto")
		return
	}
	r.routing = strings.ToLower(args[0])
	r.out.Println("Routing set to " + strings.ToUpper(r.routing) + " for this interactive session.")
}

func (r *REPL) routingMode() string {
	if r.routing != "" {
		return r.routing
	}
	return r.cfg.Router.Mode
}

func (r *REPL) combineRouting(model, effort bool) string {
	switch {
	case model && effort:
		return config.RouteAuto
	case model:
		return config.RouteModelAuto
	case effort:
		return config.RouteEffortAuto
	}
	return config.RouteManual
}

// modelRouting handles /model auto, /model manual and /model list. It
// reports whether args were one of those.
func (r *REPL) modelRouting(ctx context.Context, args []string) bool {
	if len(args) != 1 {
		return false
	}
	switch strings.ToLower(args[0]) {
	case "auto":
		r.modelOverrides = map[string]string{}
		r.routing = r.combineRouting(true, r.cfg.Router.EffortAuto(r.routingMode()))
		r.out.Println("Model is chosen automatically per task (routing " + strings.ToUpper(r.routing) + ").")
		r.out.Println(r.out.Dim("  A continuing conversation keeps its model; only models the CLI lists for your account are chosen."))
		return true
	case "manual":
		r.routing = r.combineRouting(false, r.cfg.Router.EffortAuto(r.routingMode()))
		r.out.Println("Model selection is manual: the configured model (or the CLI default) is used unless you choose one with /model <name>.")
		return true
	case "list":
		r.listModels(ctx)
		return true
	}
	return false
}

// listModels shows the models each provider CLI reports.
func (r *REPL) listModels(ctx context.Context) {
	r.cmdModels(ctx, nil)
}

// cmdModels implements /models [refresh|capabilities|<model>].
func (r *REPL) cmdModels(ctx context.Context, args []string) {
	o := orchestrator.ModelViewOptions{Discover: true}
	ro := modelview.Options{Compact: true}
	detail := ""
	for _, a := range args {
		switch strings.ToLower(a) {
		case "refresh", "--refresh":
			o.Force = true
		case "capabilities", "--capabilities", "caps":
			ro.Capabilities = true
		default:
			detail = a
		}
	}
	views := r.engine.ModelViews(ctx, o)
	if detail != "" {
		v, m, ok := orchestrator.FindModel(views, detail)
		if !ok {
			r.out.Error(fmt.Sprintf("model %q: no provider lists, documents or has run it", detail))
			if known := modelview.KnownModelIDs(views); len(known) > 0 {
				r.out.Println("  " + r.out.Dim("known: "+strings.Join(known, ", ")))
			}
			return
		}
		modelview.RenderDetails(r.out, v, m)
		r.out.Println()
		return
	}
	r.out.Section("Models")
	modelview.Render(r.out, views, ro)
	r.out.Println(r.out.Dim("  /models refresh · /models capabilities · /models <model> for details"))
	r.out.Println()
}

// providerOfModel returns the provider whose discovered, observed or
// documented models include id ("" when none or more than one does).
func (r *REPL) providerOfModel(id string) string {
	views := r.engine.ModelViews(context.Background(), orchestrator.ModelViewOptions{})
	found := ""
	for _, v := range views {
		if _, _, ok := orchestrator.FindModel([]orchestrator.ModelView{v}, id); ok {
			if found != "" && found != v.Provider {
				return ""
			}
			found = v.Provider
		}
	}
	return found
}

// pinnedProvider returns the provider the session is pinned to ("claude"
// or "antigravity"), or "" when routing picks it (auto, manual).
func (r *REPL) pinnedProvider() string {
	switch r.providerMode {
	case account.ProviderClaude, account.ProviderAntigravity:
		return r.providerMode
	}
	return ""
}

// statusLine is the status bar shown above the composer: provider, account,
// model, effort, routing, quota and branch. Unknown quota is "Quota: N/A".
func (r *REPL) statusLine() string {
	// prov is the pinned provider; "" in auto and manual mode, which show
	// both providers (manual is a routing mode, not a provider name).
	prov := r.pinnedProvider()
	parts := []string{strings.ToUpper(r.providerMode)}
	shown := []string{account.ProviderClaude, account.ProviderAntigravity}
	if prov != "" {
		shown = []string{prov}
	}
	for _, p := range shown {
		seg := p
		if a := r.selectedAccount(p); a != nil {
			seg += ":" + a.ID
			if a.PlanLabel != "" {
				seg += "(" + a.PlanLabel + ")"
			}
		}
		parts = append(parts, seg)
	}
	model := "auto"
	if prov != "" && r.modelOverrides[prov] != "" {
		model = r.modelOverrides[prov]
	} else if !r.cfg.Router.ModelAuto(r.routingMode()) {
		model = "manual"
	}
	parts = append(parts, "Model "+model)
	effort := "auto"
	if r.effortOverride != "" {
		effort = r.effortOverride
	} else if !r.cfg.Router.EffortAuto(r.routingMode()) {
		effort = "off"
	}
	parts = append(parts, "Effort "+effort, "Routing "+strings.ToUpper(r.routingMode()))
	if r.cfg.Computer.Browser {
		parts = append(parts, "Browser on")
	}
	if r.cfg.Accounts.Quota.ShowStatusBar {
		q := "Quota: N/A"
		if r.engine.Quota != nil {
			qp := prov
			if qp == "" {
				qp = account.ProviderClaude
			}
			q = quota.StatusSegment(r.engine.Quota.Cached(quota.Target{Provider: qp, Account: r.selectedAccount(qp)}))
			if !strings.HasPrefix(q, "Quota") {
				q = "Quota " + q
			}
		}
		parts = append(parts, q)
	}
	if r.engine.Branch != "" {
		parts = append(parts, "branch "+r.engine.Branch)
	}
	return strings.Join(parts, " · ")
}

// startupAccounts labels the account each provider would use, for the
// startup banner ("work (Max)"). Providers on their own login are left out.
func (r *REPL) startupAccounts() map[string]string {
	out := map[string]string{}
	for _, p := range []string{account.ProviderClaude, account.ProviderAntigravity} {
		if a := r.selectedAccount(p); a != nil {
			label := a.ID
			if a.PlanLabel != "" {
				label += " (" + a.PlanLabel + ")"
			}
			out[p] = label
		}
	}
	return out
}
