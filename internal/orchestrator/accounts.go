package orchestrator

import (
	"context"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/account"
	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/quota"
	"github.com/RidTheWann/ROrchestrator/internal/session"
)

// openAccounts loads the user-level account registry and quota cache.
// Failures degrade to the native login (the v0.7 behaviour) with a warning.
func (e *Engine) openAccounts() {
	if e.Cfg == nil || !e.Cfg.Accounts.Enabled {
		return
	}
	reg, warns, err := account.OpenDefault()
	for _, w := range warns {
		e.Out.Warn(w)
	}
	if err != nil {
		e.Out.Warn("accounts unavailable, using native provider logins: " + err.Error())
		return
	}
	e.Accounts = reg
	if e.Cfg.Accounts.Quota.Enabled {
		e.Quota = NewQuotaManager(e.Cfg, reg)
	}
}

// NewQuotaManager builds the quota manager for a configuration.
func NewQuotaManager(cfg *config.Config, reg *account.Registry) *quota.Manager {
	path := ""
	if d, err := config.UserStateDir(); err == nil {
		if err := os.MkdirAll(d, 0o700); err == nil {
			path = quota.DefaultCachePath(d)
		}
	}
	return &quota.Manager{Cache: quota.OpenCache(path), Registry: reg, AgyPath: cfg.ProviderConfig("antigravity").Path,
		RefreshInterval: cfg.Accounts.Quota.RefreshInterval.Duration}
}

// Checker returns an account checker using the configured CLI paths.
func (e *Engine) Checker() *account.Checker {
	return &account.Checker{Registry: e.Accounts, ClaudePath: e.Cfg.ProviderConfig("claude").Path,
		AgyPath: e.Cfg.ProviderConfig("antigravity").Path}
}

// SelectAccount chooses the account for a new conversation of providerName.
// A nil account means the provider's native login (no registered account).
func (e *Engine) SelectAccount(opts RunOptions, providerName string) (*account.Account, string, error) {
	if e.Accounts == nil {
		if opts.Account != "" {
			return nil, "", fmt.Errorf("%w: %s (accounts are disabled or unavailable)", account.ErrNotFound, opts.Account)
		}
		return nil, "native login", nil
	}
	explicit := ""
	if opts.Account != "" {
		if a, err := e.Accounts.Get(opts.Account); err == nil && a.Provider == providerName {
			explicit = opts.Account
		} else if err != nil {
			return nil, "", err
		}
	}
	in := account.SelectInput{Provider: providerName, Explicit: explicit,
		Interactive: opts.ProviderAccounts[providerName], ConfigDefault: e.Cfg.Accounts.DefaultAccount(providerName),
		Auto: e.Cfg.Accounts.AutoSelection}
	if e.Quota != nil {
		in.Quota = func(id string) account.QuotaState { return e.Quota.State(providerName, id) }
	}
	sel, err := e.Accounts.Select(in)
	if err != nil {
		return nil, "", err
	}
	return sel.Account, sel.Reason, nil
}

// accountForSession returns the account a stored session belongs to. A
// session without an account belongs to the native login: the account that
// represents it, if registered. A session whose account is gone is
// orphaned and never reassigned.
func (e *Engine) accountForSession(s *session.Session) (*account.Account, error) {
	if s.AccountID == "" {
		if e.Accounts != nil {
			for _, a := range e.Accounts.ForProvider(s.Provider) {
				if a.Isolation == account.IsolationNative {
					return a, nil
				}
			}
		}
		return nil, nil
	}
	if e.Accounts == nil {
		return nil, fmt.Errorf("session %s belongs to account %s, but accounts are disabled or unavailable", s.ID, s.AccountID)
	}
	a, err := e.Accounts.Get(s.AccountID)
	if err != nil {
		return nil, fmt.Errorf("session %s belongs to account %s, which is no longer registered; the session is orphaned and will not be resumed with another account", s.ID, s.AccountID)
	}
	if !a.Enabled {
		return nil, fmt.Errorf("session %s belongs to account %s, which is disabled (enable it with `RO accounts enable %s`)", s.ID, a.ID, a.ID)
	}
	return a, nil
}

// matcher returns the session matcher of an execution identity.
func matcher(a *account.Account) session.AccountMatcher {
	return func(id string) bool { return account.SessionBelongs(id, a) }
}

func accountID(a *account.Account) string {
	if a == nil {
		return ""
	}
	return a.ID
}

func accountLabel(a *account.Account, providerName string) string {
	if a == nil {
		return "the native " + providerName + " login"
	}
	return "account " + a.ID
}

// providerFor returns the adapter bound to an account's authentication
// context. Native identities use the shared adapter unchanged.
func (e *Engine) providerFor(name string, a *account.Account) (provider.Provider, error) {
	p, ok := e.Providers[name]
	if !ok {
		return nil, fmt.Errorf("unknown provider %s", name)
	}
	if a == nil || a.Isolation == account.IsolationNative {
		return p, nil
	}
	if e.Accounts == nil {
		return nil, fmt.Errorf("account %s cannot be used: accounts are unavailable", a.ID)
	}
	env, err := e.Accounts.EnvFor(a)
	if err != nil {
		return nil, err
	}
	b, ok := p.(provider.EnvBinder)
	if !ok {
		return nil, fmt.Errorf("%w: the %s adapter cannot run under account %s", provider.ErrNotIsolated, name, a.ID)
	}
	return b.WithEnv(env), nil
}

// checkAccountAuth verifies an account the router is about to use.
func (e *Engine) checkAccountAuth(ctx context.Context, p provider.Provider, a *account.Account) provider.AuthStatus {
	if a == nil || a.Isolation == account.IsolationNative {
		st, err := p.AuthStatus(ctx)
		if err != nil && st.Detail == "" {
			st.Detail = err.Error()
		}
		if a != nil && e.Accounts != nil {
			_ = e.Accounts.RecordStatus(a.ID, account.Status{State: st.State, Method: st.Method, Detail: st.Detail, CheckedAt: nowUTC()})
		}
		return st
	}
	st := e.Checker().Check(ctx, a)
	if e.Accounts != nil {
		_ = e.Accounts.RecordStatus(a.ID, st)
	}
	return provider.AuthStatus{State: st.State, Method: st.Method, Detail: st.Detail}
}

// rateLimitHint tells the user how to continue after a usage limit without
// switching accounts on their behalf.
func (e *Engine) rateLimitHint(providerName string, a *account.Account) string {
	if e.Accounts == nil {
		return ""
	}
	others := 0
	for _, o := range e.Accounts.ForProvider(providerName) {
		if (a == nil || o.ID != a.ID) && o.Enabled && o.Isolated() {
			others++
		}
	}
	if others == 0 {
		return ""
	}
	return fmt.Sprintf("%s reported a usage or rate limit. ROrchestrator does not switch accounts automatically to get around provider limits; to continue with another account, choose it yourself (`/account use <id>` or `RO --account <id> …`).",
		accountLabel(a, providerName))
}

// ProfileDirOf returns an account's profile directory (for diagnostics).
func (e *Engine) ProfileDirOf(a *account.Account) string {
	if e.Accounts == nil || a == nil || a.Isolation != account.IsolationConfigDir {
		return ""
	}
	return filepath.Join(e.Accounts.Dir(), a.Provider, a.ID)
}

func nowUTC() time.Time { return time.Now().UTC() }

// onceSet reports each key as new exactly once (safe for concurrent use).
type onceSet struct {
	mu   sync.Mutex
	seen map[string]bool
}

func (s *onceSet) first(key string) bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.seen[key] {
		return false
	}
	if s.seen == nil {
		s.seen = map[string]bool{}
	}
	s.seen[key] = true
	return true
}

// inheritPersonal prepares what an isolated Claude account inherits from
// the personal Claude Code configuration for this run (MCP servers, enabled
// plugins, personal skills, commands and agents) and sets it on req. Without
// it they are invisible to the account, which has its own
// CLAUDE_CONFIG_DIR. Problems are warnings and never fail the task.
func (e *Engine) inheritPersonal(ctx context.Context, p provider.Provider, providerName string, a *account.Account, workDir string, req *provider.TaskRequest) {
	if providerName != "claude" || a == nil || a.Isolation != account.IsolationConfigDir || e.Accounts == nil || e.Cfg == nil {
		return
	}
	inh := e.Cfg.Accounts.Inherit
	opts := account.InheritOptions{MCPServers: inh.MCPServers, Plugins: inh.Plugins, Personal: inh.Skills}
	if req.Permission == provider.PermReadOnly {
		// Read-only runs pre-approve only Read, Grep and Glob, so MCP
		// tools could never be used there: do not start the servers.
		opts.MCPServers = false
	}
	if !opts.MCPServers && !opts.Plugins && !opts.Personal {
		return
	}
	personal := e.PersonalClaude
	if personal.ConfigDir == "" {
		var err error
		if personal, err = account.PersonalClaudeFrom(os.Environ()); err != nil {
			e.inheritWarn("personal", "personal Claude Code configuration not inherited: "+err.Error())
			return
		}
	}
	in, err := e.Accounts.PrepareInherited(a, personal, []string{e.Root, workDir}, opts)
	if err != nil {
		e.inheritWarn("prepare:"+a.ID, fmt.Sprintf("account %s does not inherit your personal Claude Code configuration: %v", a.ID, err))
		return
	}
	for _, pr := range in.Problems {
		e.inheritWarn("problem:"+a.ID+":"+pr, fmt.Sprintf("account %s: could not inherit personal %s", a.ID, pr))
	}
	if in.Empty() {
		return
	}
	inst, err := p.Detect(ctx)
	if err != nil {
		return
	}
	caps := inst.Capabilities
	if in.MCPConfig != "" && !caps.Has("--mcp-config") {
		e.inheritWarn("no-mcp-config", "your personal MCP servers are not passed on: this Claude Code version has no --mcp-config flag (update it with `claude update`)")
		in.MCPConfig, in.MCPServers = "", nil
	}
	if len(in.PluginDirs) > 0 && !caps.Has("--plugin-dir") {
		e.inheritWarn("no-plugin-dir", "your personal plugins and skills are not passed on: this Claude Code version has no --plugin-dir flag (update it with `claude update`)")
		in.PluginDirs, in.Plugins, in.Personal = nil, nil, nil
	}
	req.MCPConfig, req.PluginDirs = in.MCPConfig, in.PluginDirs
	if e.mcpNotes.first("loaded:" + a.ID) {
		var parts []string
		if len(in.MCPServers) > 0 {
			parts = append(parts, "MCP "+strings.Join(in.MCPServers, ", "))
		}
		if len(in.Plugins) > 0 {
			parts = append(parts, "plugins "+strings.Join(in.Plugins, ", "))
		}
		for _, d := range []string{"skills", "commands", "agents"} {
			if n := in.Personal[d]; n > 0 {
				parts = append(parts, fmt.Sprintf("%d %s", n, d))
			}
		}
		if len(parts) > 0 {
			e.Out.Info(fmt.Sprintf("account %s inherits from your personal Claude Code config: %s", a.ID, strings.Join(parts, "; ")))
		}
	}
	if req.Permission != provider.PermFull && len(in.MCPServers) > 0 {
		if need := account.MCPServersNeedingApproval(in.MCPServers, req.AllowedTools); len(need) > 0 {
			rules := make([]string, len(need))
			for i, n := range need {
				rules[i] = fmt.Sprintf("%q", "mcp__"+n)
			}
			e.inheritWarn("approve:"+strings.Join(need, ","), fmt.Sprintf(
				"tools of MCP server(s) %s need approval, which a headless run cannot ask for, so Claude Code will deny them; to allow them, set in your user config: [permissions] allow_personal_tools = true (or claude_allowed_tools = [%s])",
				strings.Join(need, ", "), strings.Join(rules, ", ")))
		}
	}
}

// allowPersonalTools pre-approves, for a Claude Code run that edits, the
// tools the user set up themselves (see account.PersonalToolRules): a
// headless run cannot ask for permission, so they would be denied. Read-only
// runs keep their fixed tool list, and full-permission runs need nothing.
func (e *Engine) allowPersonalTools(providerName string, a *account.Account, workDir string, req *provider.TaskRequest) {
	if providerName != "claude" || e.Cfg == nil || !e.Cfg.Permissions.AllowPersonalTools {
		return
	}
	if req.Permission == provider.PermReadOnly || req.Permission == provider.PermFull {
		return
	}
	personal := e.PersonalClaude
	if personal.ConfigDir == "" {
		var err error
		if personal, err = account.PersonalClaudeFrom(os.Environ()); err != nil {
			return
		}
	}
	profile := ""
	if a != nil && a.Isolation == account.IsolationConfigDir && e.Accounts != nil {
		profile, _ = e.Accounts.ProfileDir(a)
	}
	rules := account.PersonalToolRules(personal, profile, []string{e.Root, workDir})
	have := map[string]bool{}
	merged := make([]string, 0, len(req.AllowedTools)+len(rules))
	for _, r := range req.AllowedTools {
		have[r] = true
		merged = append(merged, r)
	}
	added := 0
	for _, r := range rules {
		if !have[r] {
			have[r] = true
			merged = append(merged, r)
			added++
		}
	}
	req.AllowedTools = merged
	if added > 0 && e.mcpNotes.first("allowed:"+accountID(a)) {
		what := "your skills"
		if servers := len(rules) - 1; servers > 0 { // all but the Skill rule
			what = fmt.Sprintf("your %d MCP server(s) and skills", servers)
		}
		e.Out.Info("Claude Code may use " + what + " without asking (permissions.allow_personal_tools)")
	}
}

// useBrowser turns on Claude in Chrome for the run when [computer] browser
// is on and the provider can do it; otherwise it says why once.
func (e *Engine) useBrowser(ctx context.Context, p provider.Provider, providerName string, req *provider.TaskRequest) {
	if e.Cfg == nil || !e.Cfg.Computer.Browser || req.Permission == provider.PermReadOnly {
		return
	}
	if providerName != "claude" {
		e.inheritWarn("browser:"+providerName, providerName+" cannot control the browser from a headless run; computer use works with Claude Code (use /provider claude)")
		return
	}
	inst, err := p.Detect(ctx)
	if err != nil {
		return
	}
	if !inst.Capabilities.Has("--chrome") {
		e.inheritWarn("browser:no-chrome", "this Claude Code version has no --chrome flag, so the browser is not used (update it with `claude update`)")
		return
	}
	req.Browser = true
	if e.mcpNotes.first("browser") {
		e.Out.Info("Claude in Chrome is on: Claude Code can open pages, click, type and read them in your Chrome (needs the Claude in Chrome extension)")
	}
}

func (e *Engine) inheritWarn(key, msg string) {
	if e.mcpNotes.first("warn:" + key) {
		e.Out.Warn(msg)
	}
}
