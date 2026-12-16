package cli

import (
	"bufio"
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"sort"
	"strings"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/account"
	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/orchestrator"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/provider/antigravity"
	"github.com/RidTheWann/ROrchestrator/internal/provider/claude"
	"github.com/RidTheWann/ROrchestrator/internal/quota"
	"github.com/RidTheWann/ROrchestrator/internal/session"
	"github.com/RidTheWann/ROrchestrator/internal/ui"
)

// accountsCtx bundles what every accounts subcommand needs.
type accountsCtx struct {
	root string
	cfg  *config.Loaded
	reg  *account.Registry
	eng  *orchestrator.Engine
}

func (a *App) openAccounts(ctx context.Context) (*accountsCtx, error) {
	root, cfg, err := a.load(ctx)
	if err != nil {
		return nil, err
	}
	if !cfg.Accounts.Enabled {
		return nil, fmt.Errorf("account management is disabled (accounts.enabled = false in the user config)")
	}
	reg, warns, err := account.OpenDefault()
	for _, w := range warns {
		a.errOut.Warn(w)
	}
	if err != nil {
		return nil, err
	}
	eng := a.engine(ctx, root, cfg)
	eng.Accounts = reg
	eng.Quota = orchestrator.NewQuotaManager(cfg.Config, reg)
	return &accountsCtx{root: root, cfg: cfg, reg: reg, eng: eng}, nil
}

func (a *App) cmdAccounts(ctx context.Context, args []string) error {
	sub := "list"
	if len(args) > 0 && !strings.HasPrefix(args[0], "-") {
		sub, args = args[0], args[1:]
	}
	switch sub {
	case "list", "ls":
		return a.accountsList(ctx, args)
	case "add":
		return a.accountsAdd(ctx, args)
	case "login":
		return a.accountsLogin(ctx, args)
	case "status":
		return a.accountsStatus(ctx, args)
	case "use":
		return a.accountsSimple(ctx, "use", args, func(r *account.Registry, id string) (string, error) {
			acc, err := r.Use(id)
			if err != nil {
				return "", err
			}
			return fmt.Sprintf("New %s conversations will use %s. Existing conversations keep their own account.", account.DisplayProvider(acc.Provider), acc.ID), nil
		})
	case "default":
		return a.accountsSimple(ctx, "default", args, func(r *account.Registry, id string) (string, error) {
			acc, err := r.SetDefault(id)
			if err != nil {
				return "", err
			}
			return fmt.Sprintf("%s is now the default %s account.", acc.ID, account.DisplayProvider(acc.Provider)), nil
		})
	case "enable", "disable":
		on := sub == "enable"
		return a.accountsSimple(ctx, sub, args, func(r *account.Registry, id string) (string, error) {
			acc, err := r.SetEnabled(id, on)
			if err != nil {
				return "", err
			}
			if on {
				return fmt.Sprintf("Enabled %s.", acc.ID), nil
			}
			return fmt.Sprintf("Disabled %s. Its conversations are kept and will not be resumed with another account.", acc.ID), nil
		})
	case "rename":
		return a.accountsSet(ctx, "rename", args, "<id> <display name>", func(r *account.Registry, id, v string) (*account.Account, error) { return r.Rename(id, v) })
	case "plan":
		return a.accountsSet(ctx, "plan", args, "<id> <label>", func(r *account.Registry, id, v string) (*account.Account, error) { return r.SetPlan(id, v) })
	case "model":
		return a.accountsSet(ctx, "model", args, "<id> <model|->", func(r *account.Registry, id, v string) (*account.Account, error) {
			if v == "-" {
				v = ""
			}
			return r.SetModel(id, v)
		})
	case "remove", "rm":
		return a.accountsRemove(ctx, args)
	case "doctor":
		return a.accountsDoctor(ctx, args)
	case "sync-agy":
		return a.accountsSyncAgy(ctx, args)
	}
	return usagef("unknown accounts subcommand %q (see `%s accounts --help`)", sub, a.binaryName())
}

// accountView is the JSON/table representation of an account. It carries no
// credentials and no account e-mail addresses.
type accountView struct {
	ID         string          `json:"id"`
	Provider   string          `json:"provider"`
	Name       string          `json:"name"`
	PlanLabel  string          `json:"plan_label,omitempty"`
	Enabled    bool            `json:"enabled"`
	Isolation  string          `json:"isolation"`
	Model      string          `json:"model,omitempty"`
	Default    bool            `json:"default"`
	Active     bool            `json:"active"`
	Auth       string          `json:"auth"`
	AuthDetail string          `json:"auth_detail,omitempty"`
	CheckedAt  *time.Time      `json:"checked_at,omitempty"`
	ProfileDir string          `json:"profile_dir,omitempty"`
	Status     *account.Status `json:"-"`
}

func viewOf(r *account.Registry, acc *account.Account) accountView {
	v := accountView{ID: acc.ID, Provider: acc.Provider, Name: acc.Name, PlanLabel: acc.PlanLabel, Enabled: acc.Enabled,
		Isolation: acc.Isolation, Model: acc.Model, Default: r.DefaultID(acc.Provider) == acc.ID,
		Active: r.ActiveID(acc.Provider) == acc.ID, Auth: string(acc.State()), Status: acc.LastStatus}
	if acc.LastStatus != nil {
		v.AuthDetail = acc.LastStatus.Detail
		t := acc.LastStatus.CheckedAt
		v.CheckedAt = &t
	}
	if acc.Isolation == account.IsolationConfigDir {
		v.ProfileDir = filepath.Join(r.Dir(), acc.Provider, acc.ID)
	}
	return v
}

// authLabel is the display label of an auth state ("NOT AUTHENTICATED" for
// a signed-out login).
func authLabel(s provider.AuthState) string {
	if s == provider.AuthMissing {
		return "NOT AUTHENTICATED"
	}
	return s.Label()
}

func isolationText(iso string) string {
	switch iso {
	case account.IsolationConfigDir:
		return "own profile"
	case account.IsolationNative:
		return "native login"
	}
	return iso
}

func (a *App) accountsList(ctx context.Context, args []string) error {
	fs := a.newFlags("accounts list", "accounts list [--json]")
	jsonFlag := fs.Bool("json", false, "output machine-readable JSON")
	if _, err := parse(fs, args); err != nil {
		return err
	}
	if *jsonFlag {
		a.jsonOut = true
	}
	ac, err := a.openAccounts(ctx)
	if err != nil {
		return err
	}
	var views []accountView
	for _, acc := range ac.reg.List() {
		views = append(views, viewOf(ac.reg, acc))
	}
	if a.jsonOut {
		if views == nil {
			views = []accountView{}
		}
		return a.printJSON(map[string]any{"registry": ac.reg.Path(), "accounts": views})
	}
	a.printAccountTable(views, false)
	a.printAntigravityPanel(ctx, ac.cfg, ac.reg, false, nil)
	return nil
}

func (a *App) printAccountTable(views []accountView, fresh bool) {
	p := a.out
	p.Title("Accounts")
	if len(views) == 0 {
		p.Println("No accounts registered. ROrchestrator uses each CLI's own native login.")
		p.Println()
		p.Println("Add one with:")
		p.Println("  " + a.binaryName() + " accounts add claude")
		p.Println("  " + a.binaryName() + " accounts add antigravity")
		return
	}
	rows := [][]string{{p.Bold("ID"), p.Bold("PROVIDER"), p.Bold("PLAN"), p.Bold("AUTH"), p.Bold("CONTEXT"), p.Bold("ROLE")}}
	for _, v := range views {
		var role []string
		if v.Active {
			role = append(role, "active")
		}
		if v.Default {
			role = append(role, "default")
		}
		if !v.Enabled {
			role = append(role, "DISABLED")
		}
		auth := authLabel(provider.AuthState(v.Auth))
		if !fresh && v.CheckedAt != nil {
			auth += p.Dim(" (" + v.CheckedAt.Local().Format("Jan 02 15:04") + ")")
		} else if !fresh && v.Auth == string(provider.AuthUnknown) {
			auth += p.Dim(" (not checked)")
		}
		plan := v.PlanLabel
		if plan == "" {
			plan = "-"
		}
		rows = append(rows, []string{v.ID, account.DisplayProvider(v.Provider), plan, p.Badge(authLabel(provider.AuthState(v.Auth))) + strings.TrimPrefix(auth, authLabel(provider.AuthState(v.Auth))),
			isolationText(v.Isolation), strings.Join(role, ", ")})
	}
	p.Rows(rows)
	p.Println()
	if !fresh {
		p.Println(p.Dim("Auth states are from the last check; run `" + a.binaryName() + " accounts status` to verify now."))
	}
	p.Println(p.Dim("Plan labels are informational only; ROrchestrator does not verify subscription tiers."))
}

func (a *App) accountsStatus(ctx context.Context, args []string) error {
	fs := a.newFlags("accounts status", "accounts status [<id>] [--json]")
	jsonFlag := fs.Bool("json", false, "output machine-readable JSON")
	pos, err := parse(fs, args)
	if err != nil {
		return err
	}
	if *jsonFlag {
		a.jsonOut = true
	}
	ac, err := a.openAccounts(ctx)
	if err != nil {
		return err
	}
	targets := ac.reg.List()
	if len(pos) > 0 {
		acc, err := ac.reg.Get(pos[0])
		if err != nil {
			return err
		}
		targets = []*account.Account{acc}
	}
	if !a.jsonOut && len(targets) > 0 {
		a.out.Info(fmt.Sprintf("checking %d account(s) with the native CLIs", len(targets)))
	}
	ac.eng.Checker().CheckAll(ctx, targets)
	var views []accountView
	for _, t := range targets {
		if acc, err := ac.reg.Get(t.ID); err == nil {
			views = append(views, viewOf(ac.reg, acc))
		}
	}
	if a.jsonOut {
		if views == nil {
			views = []accountView{}
		}
		return a.printJSON(map[string]any{"accounts": views})
	}
	a.printAccountTable(views, true)
	for _, v := range views {
		if v.AuthDetail != "" && v.Auth != string(provider.AuthOK) {
			a.out.Println("  " + v.ID + ": " + v.AuthDetail)
		}
	}
	if len(pos) == 0 || pos[0] == account.AntigravityProfileID {
		a.printAntigravityPanel(ctx, ac.cfg, ac.reg, true, nil)
	}
	return nil
}

func (a *App) accountsSimple(ctx context.Context, name string, args []string, fn func(*account.Registry, string) (string, error)) error {
	fs := a.newFlags("accounts "+name, "accounts "+name+" <id>")
	pos, err := parse(fs, args)
	if err != nil {
		return err
	}
	if len(pos) != 1 {
		return usagef("usage: %s accounts %s <id>", a.binaryName(), name)
	}
	ac, err := a.openAccounts(ctx)
	if err != nil {
		return err
	}
	msg, err := fn(ac.reg, pos[0])
	if err != nil {
		return err
	}
	if a.jsonOut {
		acc, _ := ac.reg.Get(pos[0])
		if acc == nil {
			return a.printJSON(map[string]any{"ok": true})
		}
		return a.printJSON(viewOf(ac.reg, acc))
	}
	a.out.Println(msg)
	return nil
}

func (a *App) accountsSet(ctx context.Context, name string, args []string, usage string, fn func(*account.Registry, string, string) (*account.Account, error)) error {
	fs := a.newFlags("accounts "+name, "accounts "+name+" "+usage)
	pos, err := parse(fs, args)
	if err != nil {
		return err
	}
	if len(pos) < 2 {
		return usagef("usage: %s accounts %s %s", a.binaryName(), name, usage)
	}
	ac, err := a.openAccounts(ctx)
	if err != nil {
		return err
	}
	acc, err := fn(ac.reg, pos[0], strings.Join(pos[1:], " "))
	if err != nil {
		return err
	}
	if a.jsonOut {
		return a.printJSON(viewOf(ac.reg, acc))
	}
	a.out.Println(fmt.Sprintf("Updated %s.", acc.ID))
	return nil
}

// ---- add / onboarding ----------------------------------------------------

func (a *App) interactiveTerminal() bool {
	return ui.IsTerminal(a.Stdin) && ui.IsTerminal(a.Stdout)
}

// ask prompts for a line on an interactive terminal.
func (a *App) ask(r *bufio.Reader, label, def string) string {
	if def != "" {
		fmt.Fprintf(a.Stdout, "%s [%s]: ", label, def)
	} else {
		fmt.Fprintf(a.Stdout, "%s: ", label)
	}
	line, _ := r.ReadString('\n')
	line = strings.TrimSpace(line)
	if line == "" {
		return def
	}
	return line
}

func (a *App) askYes(r *bufio.Reader, label string, def bool) bool {
	hint := "[y/N]"
	if def {
		hint = "[Y/n]"
	}
	fmt.Fprintf(a.Stdout, "%s %s ", label, hint)
	line, _ := r.ReadString('\n')
	switch strings.ToLower(strings.TrimSpace(line)) {
	case "":
		return def
	case "y", "yes":
		return true
	}
	return false
}

func suggestAccountID(r *account.Registry, providerName, plan string) string {
	prefix := "claude"
	if providerName == account.ProviderAntigravity {
		prefix = "agy"
	}
	if p := strings.ToLower(strings.TrimSpace(plan)); p != "" {
		p = strings.Map(func(c rune) rune {
			if (c >= 'a' && c <= 'z') || (c >= '0' && c <= '9') {
				return c
			}
			return -1
		}, p)
		if p != "" {
			prefix += "-" + p
		}
	}
	for i := 1; ; i++ {
		id := fmt.Sprintf("%s-%d", prefix, i)
		if _, err := r.Get(id); err != nil {
			return id
		}
	}
}

func (a *App) accountsAdd(ctx context.Context, args []string) error {
	fs := a.newFlags("accounts add", "accounts add <claude|antigravity> [<id>] [options]")
	id := fs.String("id", "", "account ID (lowercase letters, digits, '.', '_' or '-')")
	name := fs.String("name", "", "display name (default: the ID)")
	plan := fs.String("plan", "", "informational plan label, e.g. Pro, Max, Flash (not verified)")
	model := fs.String("model", "", "preferred model for this account")
	native := fs.Bool("native", false, "Claude only: register the CLI's existing global login instead of a new isolated profile")
	noLogin := fs.Bool("no-login", false, "register only; do not launch the provider's sign-in")
	yes := fs.Bool("yes", false, "accept the defaults and confirmations without prompting")
	pos, err := parse(fs, args)
	if err != nil {
		return err
	}
	if len(pos) == 0 {
		return usagef("usage: %s accounts add <claude|antigravity> [<id>]", a.binaryName())
	}
	prov := strings.ToLower(pos[0])
	if prov == "agy" || prov == "gemini" {
		prov = account.ProviderAntigravity
	}
	if !account.ValidProvider(prov) {
		return usagef("unknown provider %q (use claude or antigravity)", pos[0])
	}
	if len(pos) > 1 && *id == "" {
		*id = pos[1]
	}
	if *native && prov != account.ProviderClaude {
		return usagef("--native applies to Claude accounts; the Antigravity profile always represents the native agy login")
	}
	caps := account.StaticCapabilities(prov)
	if !caps.SupportsMultipleAccounts && *id == "" {
		*id = account.AntigravityProfileID
	}
	ac, err := a.openAccounts(ctx)
	if err != nil {
		return err
	}
	interactive := a.interactiveTerminal() && !*yes && !a.jsonOut
	in := bufio.NewReader(a.Stdin)
	p := a.out

	// Single-profile providers (Antigravity) refuse a second account before
	// asking anything.
	if !caps.SupportsMultipleAccounts {
		if existing := ac.reg.ForProvider(prov); len(existing) > 0 {
			return fmt.Errorf("%w: the %s profile %q is already registered. Its official CLI supports one native account; switch it yourself with `agy logout` and `agy login`", account.ErrSingleProfile, account.DisplayProvider(prov), existing[0].ID)
		}
		if *id != account.AntigravityProfileID {
			return fmt.Errorf("%w: the %s profile is always named %q (multiple accounts are not supported by its official CLI)", account.ErrSingleProfile, account.DisplayProvider(prov), account.AntigravityProfileID)
		}
	}
	if !a.jsonOut {
		p.Title("Add " + account.DisplayProvider(prov) + " account")
		switch {
		case prov == account.ProviderClaude && *native:
			p.Println("This account represents Claude Code's own global login (the one `claude` uses by default).")
		case prov == account.ProviderClaude:
			p.Println("This account gets its own private Claude Code profile directory (CLAUDE_CONFIG_DIR).")
			p.Println("You sign in inside that profile with Claude Code's official login; ROrchestrator never sees the credentials.")
		default:
			p.Println("The Antigravity profile \"default\" represents the agy CLI's own native login.")
			p.Println("Antigravity supports a single native account: ROrchestrator stores only this profile's")
			p.Println("metadata, never starts `agy login` or `agy logout`, and never switches accounts.")
		}
		p.Println()
	}
	if interactive {
		if *plan == "" {
			*plan = a.ask(in, "Plan label (informational, e.g. Pro, Max, Flash)", "")
		}
		if *id == "" && caps.SupportsMultipleAccounts {
			*id = a.ask(in, "Account ID", suggestAccountID(ac.reg, prov, *plan))
		}
		if *name == "" {
			*name = a.ask(in, "Display name", *id)
		}
	}
	if *id == "" {
		*id = suggestAccountID(ac.reg, prov, *plan)
	}
	acc, err := ac.reg.Add(account.AddOptions{Provider: prov, ID: *id, Name: *name, PlanLabel: *plan, Model: *model, Native: *native})
	if err != nil {
		return err
	}
	if a.jsonOut {
		return a.printJSON(viewOf(ac.reg, acc))
	}
	p.Println(p.Green(p.G().OK) + " Registered " + p.Bold(acc.ID) + " (" + isolationText(acc.Isolation) + ")")
	if dir, err := ac.reg.ProfileDir(acc); err == nil && acc.Isolation == account.IsolationConfigDir {
		p.Println("  Profile: " + dir)
	}
	if ac.reg.DefaultID(prov) == acc.ID {
		p.Println("  It is the default " + account.DisplayProvider(prov) + " account.")
	}
	// Sign-in: launch the native flow for isolated profiles, verify native logins.
	if acc.Isolation == account.IsolationConfigDir {
		if *noLogin {
			p.Println("  Sign in later with: " + a.binaryName() + " accounts login " + acc.ID)
			return nil
		}
		if !a.interactiveTerminal() {
			p.Println("  Not an interactive terminal; sign in later with: " + a.binaryName() + " accounts login " + acc.ID)
			return nil
		}
		if !*yes && !a.askYes(in, "Launch Claude Code sign-in for this profile now?", true) {
			p.Println("  Sign in later with: " + a.binaryName() + " accounts login " + acc.ID)
			return nil
		}
		return a.runLogin(ctx, ac, acc)
	}
	st := ac.eng.Checker().Check(ctx, acc)
	_ = ac.reg.RecordStatus(acc.ID, st)
	p.Println("  Native login: " + p.Badge(authLabel(st.State)))
	if st.State != provider.AuthOK {
		if prov == account.ProviderAntigravity {
			p.Println("  Action: run `agy login` manually, then `" + a.binaryName() + " accounts status`.")
		} else {
			p.Println("  Sign in with `claude` (or `" + a.binaryName() + " accounts login " + acc.ID + "`).")
		}
	}
	return nil
}

func (a *App) accountsLogin(ctx context.Context, args []string) error {
	fs := a.newFlags("accounts login", "accounts login <id>")
	yes := fs.Bool("yes", false, "do not ask before signing in to a native (shared) login")
	pos, err := parse(fs, args)
	if err != nil {
		return err
	}
	if len(pos) != 1 {
		return usagef("usage: %s accounts login <id>", a.binaryName())
	}
	ac, err := a.openAccounts(ctx)
	if err != nil {
		return err
	}
	acc, err := ac.reg.Get(pos[0])
	if err != nil {
		return err
	}
	if !account.StaticCapabilities(acc.Provider).SupportsManagedLogin {
		st := ac.eng.Checker().Check(ctx, acc)
		_ = ac.reg.RecordStatus(acc.ID, st)
		a.out.Println(account.DisplayProvider(acc.Provider) + " manages its own sign-in; ROrchestrator does not start it.")
		a.out.Println("Authentication: " + a.out.Badge(authLabel(st.State)))
		if st.State != provider.AuthOK {
			a.out.Println("Action: run `agy login` manually, then `" + a.binaryName() + " accounts status`.")
		}
		return nil
	}
	if !a.interactiveTerminal() {
		return fmt.Errorf("signing in needs an interactive terminal: run `%s accounts login %s` in a terminal", a.binaryName(), acc.ID)
	}
	if acc.Isolation == account.IsolationNative && !*yes {
		in := bufio.NewReader(a.Stdin)
		a.out.Println(a.out.Yellow(acc.ID + " uses the CLI's global login, shared with every other use of " + account.DisplayProvider(acc.Provider) + " on this computer."))
		if !a.askYes(in, "Launch its sign-in anyway?", false) {
			return errors.New("cancelled")
		}
	}
	return a.runLogin(ctx, ac, acc)
}

func (a *App) runLogin(ctx context.Context, ac *accountsCtx, acc *account.Account) error {
	p := a.out
	p.Println()
	p.Println(p.Dim("Launching the official " + account.DisplayProvider(acc.Provider) + " sign-in. Its output is shown directly and is never recorded."))
	p.Flush()
	st, err := ac.eng.Checker().Login(ctx, acc, account.LoginIO{Stdin: a.Stdin, Stdout: a.Stdout, Stderr: a.Stderr})
	p.Println()
	p.Println("Verification: " + p.Badge(st.State.Label()))
	if st.Detail != "" {
		p.Println("  " + st.Detail)
	}
	if err != nil {
		return err
	}
	if st.State != provider.AuthOK {
		return fmt.Errorf("%s is %s after sign-in", acc.ID, st.State.Label())
	}
	return nil
}

// ---- remove --------------------------------------------------------------

func (a *App) accountsRemove(ctx context.Context, args []string) error {
	fs := a.newFlags("accounts remove", "accounts remove <id> [--delete-profile] [--yes]")
	deleteProfile := fs.Bool("delete-profile", false, "also delete the account's private profile directory, including the sign-in stored there")
	yes := fs.Bool("yes", false, "confirm without prompting (required when not on a terminal)")
	pos, err := parse(fs, args)
	if err != nil {
		return err
	}
	if len(pos) != 1 {
		return usagef("usage: %s accounts remove <id> [--delete-profile] [--yes]", a.binaryName())
	}
	ac, err := a.openAccounts(ctx)
	if err != nil {
		return err
	}
	acc, err := ac.reg.Get(pos[0])
	if err != nil {
		return err
	}
	if *deleteProfile && acc.Isolation != account.IsolationConfigDir {
		return usagef("%s has no ROrchestrator profile directory (%s); there is nothing to delete. ROrchestrator never logs out native logins", acc.ID, isolationText(acc.Isolation))
	}
	// With --json, stdout carries only the JSON result: the explanation and
	// the confirmation prompt go to stderr.
	p, promptOut := a.out, a.Stdout
	if a.jsonOut {
		p, promptOut = a.errOut, a.Stderr
	}
	if !a.jsonOut || !*yes {
		p.Println("Removing " + p.Bold(acc.ID) + " (" + account.DisplayProvider(acc.Provider) + ", " + isolationText(acc.Isolation) + "):")
		p.Println("  " + p.G().Dot + " The account is unregistered from ROrchestrator.")
		p.Println("  " + p.G().Dot + " Its conversations stay on disk, marked as belonging to a removed account; they are never resumed with another account.")
		switch {
		case *deleteProfile:
			p.Println("  " + p.Red(p.G().Warn+" Its profile directory is deleted, including the "+account.DisplayProvider(acc.Provider)+" sign-in stored in it."))
		case acc.Isolation == account.IsolationConfigDir:
			p.Println("  " + p.G().Dot + " Its profile directory (and the sign-in in it) is kept; pass --delete-profile to delete it.")
		default:
			p.Println("  " + p.G().Dot + " The native " + account.DisplayProvider(acc.Provider) + " login is not touched; no logout is run.")
		}
	}
	if !*yes {
		if !a.interactiveTerminal() {
			return usagef("refusing to remove %s without confirmation: re-run with --yes", acc.ID)
		}
		in := bufio.NewReader(a.Stdin)
		want := "yes"
		if *deleteProfile {
			want = acc.ID
			fmt.Fprintf(promptOut, "Type the account ID (%s) to confirm deleting its profile: ", acc.ID)
		} else {
			fmt.Fprint(promptOut, "Type 'yes' to continue: ")
		}
		line, _ := in.ReadString('\n')
		if strings.TrimSpace(line) != want {
			return errors.New("cancelled")
		}
	}
	res, err := ac.reg.Remove(acc.ID, *deleteProfile)
	if a.jsonOut {
		if jerr := a.printJSON(res); jerr != nil {
			return jerr
		}
		return err
	}
	if err != nil {
		return err
	}
	msg := "Removed " + acc.ID + "."
	if res.ProfileDeleted {
		msg += " Profile directory deleted."
	} else if res.ProfileDir != "" {
		msg += " Profile kept at " + res.ProfileDir + "."
	}
	p.Println(p.Green(p.G().OK) + " " + msg)
	return nil
}

// ---- doctor --------------------------------------------------------------

type accountCheck struct {
	Name   string `json:"name"`
	Status string `json:"status"` // ok | warn | fail | info
	Detail string `json:"detail"`
}

func (a *App) accountsDoctor(ctx context.Context, args []string) error {
	fs := a.newFlags("accounts doctor", "accounts doctor [--json]")
	jsonFlag := fs.Bool("json", false, "output machine-readable JSON")
	if _, err := parse(fs, args); err != nil {
		return err
	}
	if *jsonFlag {
		a.jsonOut = true
	}
	ac, err := a.openAccounts(ctx)
	if err != nil {
		return err
	}
	checks := accountDoctorChecks(ctx, ac)
	if a.jsonOut {
		return a.printJSON(map[string]any{"checks": checks})
	}
	p := a.out
	p.Title("Account diagnostics")
	rows := [][]string{}
	for _, c := range checks {
		badge := map[string]string{"ok": "OK", "warn": "WARN", "fail": "FAIL", "info": "INFO"}[c.Status]
		rows = append(rows, []string{p.Badge(badge), c.Name, c.Detail})
	}
	p.Rows(rows)
	return nil
}

func accountDoctorChecks(ctx context.Context, ac *accountsCtx) []accountCheck {
	var out []accountCheck
	add := func(name, status, detail string) { out = append(out, accountCheck{name, status, detail}) }
	reg := ac.reg
	add("Registry", "ok", reg.Path())
	if runtime.GOOS != "windows" {
		if fi, err := os.Stat(reg.Dir()); err == nil && fi.Mode().Perm()&0o077 != 0 {
			add("Registry permissions", "warn", fmt.Sprintf("%s is %v; expected owner-only (0700)", reg.Dir(), fi.Mode().Perm()))
		}
	}
	// Credential environment variables override per-profile logins.
	var present []string
	for _, n := range account.SensitiveEnvNames {
		if n == "CLAUDE_CONFIG_DIR" {
			continue
		}
		if os.Getenv(n) != "" {
			present = append(present, n)
		}
	}
	if len(present) > 0 {
		add("Credential variables", "info", "set in this shell (values not shown): "+strings.Join(present, ", ")+". ROrchestrator removes them from isolated Claude profiles so each profile uses its own sign-in.")
	}
	if os.Getenv("CLAUDE_CONFIG_DIR") != "" {
		add("CLAUDE_CONFIG_DIR", "info", "set in this shell; the native Claude login uses that directory. Isolated profiles override it per process only.")
	}
	// Claude CLI support for verified profiles.
	cl := claude.New(ac.cfg.ProviderConfig("claude").Path)
	if inst, err := cl.Detect(ctx); err != nil {
		if len(reg.ForProvider(account.ProviderClaude)) > 0 {
			add("Claude Code", "fail", "not installed or not runnable: "+err.Error())
		}
	} else {
		add("Claude Code", "ok", inst.Version+" ("+inst.Path+")")
	}
	// Antigravity.
	ag := antigravity.New(ac.cfg.ProviderConfig("antigravity").Path)
	if inst, err := ag.Detect(ctx); err == nil {
		ok, why := antigravity.UsageSupport(inst, "")
		switch {
		case ok:
			add("Antigravity quota", "ok", "`agy usage --json` expected ("+why+")")
		case why == "unknown":
			add("Antigravity quota", "info", "agy version unknown; `agy usage` will be tried on refresh")
		default:
			add("Antigravity quota", "warn", why)
		}
		_, iso := antigravity.IsolationSupport(inst.Capabilities)
		add("Antigravity accounts", "info", "single native account (profile \"default\"); multi-account NOT SUPPORTED: "+iso)
	} else if len(reg.ForProvider(account.ProviderAntigravity)) > 0 {
		add("Antigravity CLI", "fail", "not installed or not runnable: "+err.Error())
	}
	// Per-account checks.
	for _, acc := range reg.List() {
		name := "Account " + acc.ID
		switch acc.Isolation {
		case account.IsolationConfigDir:
			dir := filepath.Join(reg.Dir(), acc.Provider, acc.ID)
			fi, err := os.Lstat(dir)
			switch {
			case err != nil:
				add(name, "warn", "profile directory missing; it is recreated (empty) on next use: "+dir)
				continue
			case fi.Mode()&os.ModeSymlink != 0:
				add(name, "fail", "profile directory is a symlink and will not be used: "+dir)
				continue
			case runtime.GOOS != "windows" && fi.Mode().Perm()&0o077 != 0:
				add(name, "warn", fmt.Sprintf("profile directory permissions %v; expected 0700", fi.Mode().Perm()))
			}
		}
		if !acc.Enabled {
			add(name, "info", "disabled")
			continue
		}
		st := acc.State()
		detail := st.Label()
		if acc.LastStatus != nil && acc.LastStatus.Detail != "" {
			detail += ": " + acc.LastStatus.Detail
		}
		status := "ok"
		if st == provider.AuthUnknown {
			status, detail = "info", "not checked yet (run `RO accounts status`)"
		} else if st.Blocking() {
			status = "warn"
		}
		add(name, status, detail)
	}
	// Orphaned conversations in this project.
	if ss, err := session.Open(ac.root).List(); err == nil {
		orphans := map[string]int{}
		for _, s := range ss {
			if s.AccountID != "" {
				if _, err := reg.Get(s.AccountID); err != nil {
					orphans[s.AccountID]++
				}
			}
		}
		if len(orphans) > 0 {
			var parts []string
			for id, n := range orphans {
				parts = append(parts, fmt.Sprintf("%s (%d)", id, n))
			}
			sort.Strings(parts)
			add("Orphaned sessions", "info", "conversations of removed accounts in this project (kept, not resumable): "+strings.Join(parts, ", "))
		}
	}
	return out
}

// antigravityProfile returns the registered Antigravity profile, or the
// unregistered native "default" profile.
func antigravityProfile(reg *account.Registry) *account.Account {
	return account.AntigravityProfile(reg)
}

// printAntigravityPanel shows the single-native-account Antigravity summary.
// With fresh, the auth state is verified now with `agy login --status`.
func (a *App) printAntigravityPanel(ctx context.Context, cfg *config.Loaded, reg *account.Registry, fresh bool, qv *quota.AccountQuota) {
	path := cfg.ProviderConfig("antigravity").Path
	inst, err := antigravity.New(path).Detect(ctx)
	info := quota.AntigravityInfo{Installed: err == nil, Version: inst.Version, Auth: provider.AuthUnknown}
	prof := antigravityProfile(reg)
	if info.Installed {
		if fresh || prof.LastStatus == nil {
			st := (&account.Checker{AgyPath: path}).Check(ctx, prof)
			info.Auth, info.LastChecked = st.State, st.CheckedAt
		} else {
			info.Auth, info.LastChecked = prof.LastStatus.State, prof.LastStatus.CheckedAt
		}
	}
	if qv == nil {
		m := orchestrator.NewQuotaManager(cfg.Config, reg)
		var t *account.Account
		if reg != nil && len(reg.ForProvider(account.ProviderAntigravity)) > 0 {
			t = prof
		}
		v := m.Cached(quota.Target{Provider: account.ProviderAntigravity, Account: t})
		qv = &v
	}
	info.Quota = qv
	a.out.Println()
	for _, l := range quota.AntigravityPanel(a.out, info, a.termWidth()) {
		a.out.Println(l)
	}
}
