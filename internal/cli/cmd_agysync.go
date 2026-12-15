package cli

import (
	"bufio"
	"context"
	"errors"
	"fmt"
	"os"
	"strings"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/account"
	"github.com/RidTheWann/ROrchestrator/internal/procexec"
	"github.com/RidTheWann/ROrchestrator/internal/provider/antigravity"
	"github.com/RidTheWann/ROrchestrator/internal/security"
)

// agyCommandTimeout bounds each agy command a sync runs.
const agyCommandTimeout = 2 * time.Minute

// agySyncResult is the JSON form of `accounts sync-agy`.
type agySyncResult struct {
	DryRun bool             `json:"dry_run"`
	Steps  []agySyncOutcome `json:"steps"`
}

type agySyncOutcome struct {
	account.AgyStep
	// Status is planned | skipped | done | failed.
	Status string `json:"status"`
	Detail string `json:"detail,omitempty"`
}

// accountsSyncAgy gives the Antigravity CLI the MCP servers, plugins and
// skills of the personal Claude Code configuration that it lacks, with agy's
// own commands, after showing the plan and asking for confirmation.
func (a *App) accountsSyncAgy(ctx context.Context, args []string) error {
	fs := a.newFlags("accounts sync-agy", "accounts sync-agy [--dry-run] [--yes]")
	dryRun := fs.Bool("dry-run", false, "show what would be added to agy and change nothing")
	yes := fs.Bool("yes", false, "confirm without prompting (required when not on a terminal)")
	pos, err := parse(fs, args)
	if err != nil {
		return err
	}
	if len(pos) != 0 {
		return usagef("usage: %s accounts sync-agy [--dry-run] [--yes]", a.binaryName())
	}
	ac, err := a.openAccounts(ctx)
	if err != nil {
		return err
	}
	agy, err := antigravity.New(ac.cfg.ProviderConfig("antigravity").Path).Path()
	if err != nil {
		return fmt.Errorf("the Antigravity CLI (agy) was not found: %w", err)
	}
	run := func(args ...string) (procexec.Result, error) {
		res, err := procexec.Run(ctx, procexec.Spec{Path: agy, Args: args, Dir: ac.root, Timeout: agyCommandTimeout,
			KillGrace: time.Second, MaxStdout: 4 << 20, MaxStderr: 256 << 10})
		if err == nil && res.ExitCode != 0 {
			err = fmt.Errorf("exit code %d: %s", res.ExitCode, firstLine(security.Redact(string(res.Stderr)+string(res.Stdout))))
		}
		return res, err
	}

	// What agy has now: without it, a sync could overwrite agy's own servers.
	var state account.AgyState
	res, err := run("mcp", "list")
	if err != nil {
		return fmt.Errorf("`agy mcp list` failed, so nothing was changed: %w", err)
	}
	state.MCPServers = account.ParseAgyMCPList(string(res.Stdout))
	res, err = run("plugin", "list", "--json")
	if err != nil {
		return fmt.Errorf("`agy plugin list --json` failed, so nothing was changed: %w", err)
	}
	if state.Plugins, err = account.ParseAgyPluginList(res.Stdout); err != nil {
		return fmt.Errorf("%w; nothing was changed", err)
	}

	personal, err := account.PersonalClaudeFrom(os.Environ())
	if err != nil {
		return err
	}
	inh := ac.cfg.Accounts.Inherit
	pluginDir, counts := "", map[string]int(nil)
	if inh.Skills {
		if pluginDir, counts, err = ac.reg.PreparePersonalPlugin(personal, account.ProviderAntigravity); err != nil {
			return fmt.Errorf("could not prepare your personal skills, commands and agents: %w", err)
		}
	}
	steps, err := account.PlanAgySync(personal, []string{ac.root}, state, pluginDir, counts)
	if err != nil {
		return err
	}
	var outcomes []agySyncOutcome
	runnable := 0
	for _, s := range steps {
		if (s.Kind == "mcp" && !inh.MCPServers) || (s.Kind == "plugins" && !inh.Plugins) {
			continue
		}
		o := agySyncOutcome{AgyStep: s, Status: "planned"}
		if s.Skip != "" {
			o.Status, o.Detail = "skipped", s.Skip
		} else {
			runnable++
		}
		outcomes = append(outcomes, o)
	}

	p := a.out
	if !a.jsonOut {
		p.Println("Personal Claude Code setup (" + personal.ConfigDir + ") → Antigravity CLI (agy):")
		if len(outcomes) == 0 {
			p.Println("  Nothing to add: no MCP servers, enabled plugins or personal skills were found.")
		}
		for _, o := range outcomes {
			label := fmt.Sprintf("%-7s %s", o.Kind, o.Name)
			if o.Status == "skipped" {
				p.Println("  " + p.Dim(p.G().Dot+" "+label+" — skipped: "+o.Detail))
				continue
			}
			p.Println("  " + p.G().Dot + " " + label)
			p.Println("      " + p.Dim(o.Display))
		}
	}
	if runnable == 0 || *dryRun {
		if a.jsonOut {
			return a.printJSON(agySyncResult{DryRun: *dryRun, Steps: outcomes})
		}
		if runnable == 0 && len(outcomes) > 0 {
			p.Println(p.Green(p.G().OK) + " agy already has everything listed.")
		}
		return nil
	}
	if !*yes {
		if !a.interactiveTerminal() {
			return usagef("refusing to change agy's configuration without confirmation: re-run with --yes (or --dry-run to only look)")
		}
		fmt.Fprint(a.Stdout, "These changes are saved in agy's own configuration. Type 'yes' to continue: ")
		line, _ := bufio.NewReader(a.Stdin).ReadString('\n')
		if strings.TrimSpace(line) != "yes" {
			return errors.New("cancelled")
		}
	}
	failed := 0
	for i := range outcomes {
		o := &outcomes[i]
		if o.Status != "planned" {
			continue
		}
		res, err := run(o.Args...)
		if err != nil {
			o.Status, o.Detail = "failed", security.Redact(err.Error())
			failed++
		} else {
			o.Status, o.Detail = "done", firstLine(security.Redact(string(res.Stdout)))
		}
		if !a.jsonOut {
			if o.Status == "done" {
				p.Println(p.Green(p.G().OK) + " " + o.Kind + " " + o.Name)
			} else {
				p.Println(p.Red(p.G().Fail) + " " + o.Kind + " " + o.Name + ": " + o.Detail)
			}
		}
	}
	if a.jsonOut {
		if err := a.printJSON(agySyncResult{Steps: outcomes}); err != nil {
			return err
		}
	} else if failed == 0 {
		p.Println("Check the result with `agy mcp list` and `agy plugin list`.")
	}
	if failed > 0 {
		return fmt.Errorf("%d of %d agy changes failed", failed, runnable)
	}
	return nil
}

func firstLine(s string) string {
	s = strings.TrimSpace(s)
	if i := strings.IndexByte(s, '\n'); i >= 0 {
		s = s[:i]
	}
	return strings.TrimSpace(s)
}
