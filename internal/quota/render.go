package quota

import (
	"fmt"
	"strings"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/account"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/ui"
)

// FormatPct formats a percentage for display.
func FormatPct(v float64) string {
	if v >= 10 || v == 0 {
		return fmt.Sprintf("%.0f%%", v)
	}
	return fmt.Sprintf("%.1f%%", v)
}

// FormatReset formats a reset time relative to now.
func FormatReset(t *time.Time, now time.Time) string {
	if t == nil {
		return ""
	}
	d := t.Sub(now)
	local := t.Local()
	switch {
	case d <= 0:
		return "reset time passed"
	case d < 24*time.Hour:
		return fmt.Sprintf("resets %s (in %s)", local.Format("15:04"), roundDur(d))
	default:
		return fmt.Sprintf("resets %s (in %s)", local.Format("Mon 02 Jan 15:04"), roundDur(d))
	}
}

func roundDur(d time.Duration) string {
	if d >= 24*time.Hour {
		days := int(d.Hours()) / 24
		return fmt.Sprintf("%dd %dh", days, int(d.Hours())%24)
	}
	if d >= time.Hour {
		return fmt.Sprintf("%dh %dm", int(d.Hours()), int(d.Minutes())%60)
	}
	return fmt.Sprintf("%dm", int(d.Minutes())+1)
}

// SnapshotLine renders one snapshot as "Label [bar] 40% used · ...". Values
// that were not reported are written out as such, never drawn as zero.
func SnapshotLine(p *ui.Printer, s Snapshot, labelWidth, barWidth int, now time.Time) string {
	label := s.ResourceGroup
	if s.Source == SourceClaudeRateLimit {
		label = WindowLabel(s.ResourceGroup)
	}
	label = ui.PadRight(label, labelWidth)
	var parts []string
	if !s.Available {
		return label + " " + p.Dim("reported in a format ROrchestrator does not recognize; no value shown")
	}
	used, ok := s.Used()
	switch {
	case ok:
		parts = append(parts, p.Bar(used, barWidth)+" "+FormatPct(used)+" used")
		if s.RemainingPct != nil {
			parts = append(parts, FormatPct(*s.RemainingPct)+" left")
		}
	case s.Remaining != nil:
		txt := fmt.Sprintf("%g remaining", *s.Remaining)
		if s.Limit != nil {
			txt = fmt.Sprintf("%g of %g remaining", *s.Remaining, *s.Limit)
		}
		parts = append(parts, txt)
	default:
		parts = append(parts, p.Dim("utilization not reported"))
	}
	switch s.Status {
	case "rejected":
		parts = append(parts, p.Red("LIMIT REACHED"))
	case "allowed_warning":
		parts = append(parts, p.Yellow("WARNING"))
	}
	if r := FormatReset(s.ResetAt, now); r != "" {
		parts = append(parts, r)
	}
	if s.Stale {
		parts = append(parts, p.Yellow("STALE")+p.Dim(" (as of "+s.RetrievedAt.Local().Format("Jan 02 15:04")+")"))
	}
	return label + " " + strings.Join(parts, " "+p.G().Sep+" ")
}

// Dashboard renders the usage dashboard for the given quota views.
func Dashboard(p *ui.Printer, views []AccountQuota, width int, now time.Time, footer string) []string {
	if width > 100 {
		width = 100
	}
	if width < 44 {
		width = 44
	}
	inner := width - 4
	barWidth := 20
	if inner < 70 {
		barWidth = 12
	}
	var lines []string
	var last time.Time
	for i, prov := range []string{account.ProviderClaude, account.ProviderAntigravity} {
		var group []AccountQuota
		for _, v := range views {
			if v.Provider == prov {
				group = append(group, v)
			}
		}
		if len(group) == 0 {
			continue
		}
		if i > 0 && len(lines) > 0 {
			lines = append(lines, ui.BoxRule)
		}
		lines = append(lines, p.Bold(strings.ToUpper(account.DisplayProvider(prov))))
		for _, v := range group {
			lines = append(lines, "")
			head := p.Bold(v.Label)
			if v.AccountID != "" && v.AccountID != v.Label {
				head += p.Dim(" (" + v.AccountID + ")")
			}
			if v.PlanLabel != "" {
				head += "  " + strings.ToUpper(v.PlanLabel)
			}
			head += "  " + p.Badge(authDisplay(provider.AuthState(v.Auth)))
			if v.Level != "" {
				head += "  " + p.Dim("quota") + " " + levelBadge(p, v.Level)
			}
			lines = append(lines, head)
			if v.Provider == account.ProviderAntigravity {
				lines = append(lines, "  "+p.Dim("Native runner · single native account · multi-account NOT SUPPORTED"))
			}
			if v.LastRefresh.After(last) {
				last = v.LastRefresh
			}
			shown := 0
			for _, s := range v.Snapshots {
				lines = append(lines, "  "+SnapshotLine(p, s, 13, barWidth, now))
				shown++
			}
			if shown == 0 || (!v.Available && v.UnavailableReason != "") {
				lines = append(lines, "  "+ui.PadRight("Quota", 13)+" "+p.Dim("N/A — "+v.UnavailableReason))
			} else if v.UnavailableReason != "" {
				lines = append(lines, "  "+p.Yellow(v.UnavailableReason))
			}
			if v.Provider == account.ProviderClaude && v.DashboardURL != "" {
				lines = append(lines, "  "+p.Dim("Full plan usage: "+v.DashboardURL))
			}
		}
	}
	lines = append(lines, ui.BoxRule)
	if last.IsZero() {
		lines = append(lines, "Last refresh: never")
	} else {
		lines = append(lines, "Last refresh: "+last.Local().Format("15:04:05"))
	}
	lines = append(lines, p.Dim("Values come only from the native CLIs; unreported values are shown as N/A."))
	if footer != "" {
		lines = append(lines, footer)
	}
	return p.Box("RORCHESTRATOR USAGE", lines, width)
}

// StatusSegment is the compact quota text of the persistent status bar,
// e.g. "Session 60% · Weekly 40%" or "Quota: N/A". Unknown values are never
// shown as zero.
func StatusSegment(v AccountQuota) string {
	var parts []string
	stale := false
	for _, s := range v.Snapshots {
		if !s.Available {
			continue
		}
		if s.Stale {
			stale = true
		}
		label := s.ResourceGroup
		if s.Source == SourceClaudeRateLimit {
			label = WindowLabel(s.ResourceGroup)
		}
		switch {
		case s.Status == "rejected":
			parts = append(parts, label+": limit reached")
		case s.Source == SourceAgyUsage && s.RemainingPct != nil:
			parts = append(parts, label+": "+FormatPct(*s.RemainingPct)+" left")
		default:
			if u, ok := s.Used(); ok {
				parts = append(parts, label+": "+FormatPct(u))
			}
		}
		if len(parts) == 2 {
			break
		}
	}
	if len(parts) == 0 {
		return "Quota: N/A"
	}
	out := strings.Join(parts, " · ")
	if stale {
		out += " (stale)"
	}
	return out
}

// authDisplay is the display label of an auth state.
func authDisplay(s provider.AuthState) string {
	if s == provider.AuthMissing {
		return "NOT AUTHENTICATED"
	}
	return s.Label()
}

func levelBadge(p *ui.Printer, level string) string {
	switch level {
	case LevelAvailable:
		return p.Green(level)
	case LevelLow, LevelStale:
		return p.Yellow(level)
	case LevelExhausted:
		return p.Red(level)
	}
	return p.Dim(level)
}

// AntigravityInfo is what the Antigravity panel shows.
type AntigravityInfo struct {
	Installed   bool
	Version     string
	Auth        provider.AuthState
	Quota       *AccountQuota
	LastChecked time.Time
}

// AntigravityPanel renders the single-native-account Antigravity summary.
// It never offers account switching: Antigravity has one native login.
func AntigravityPanel(p *ui.Printer, in AntigravityInfo, width int) []string {
	if width > 60 {
		width = 60
	}
	if width < 40 {
		width = 40
	}
	g := p.G()
	rule := strings.Repeat(g.H, width)
	row := func(k, v string) string { return ui.PadRight(k, 15) + ": " + v }
	prov := "Antigravity CLI"
	if in.Version != "" && in.Version != "unknown" {
		prov += " (v" + strings.TrimPrefix(in.Version, "v") + ")"
	}
	lines := []string{p.Bold("GOOGLE ANTIGRAVITY"), p.Dim(rule), row("Provider", prov), row("Runner", "Native"),
		row("Profile", account.AntigravityProfileID)}
	auth := in.Auth
	if !in.Installed {
		auth = provider.AuthNotInstalled
	}
	lines = append(lines, row("Authentication", p.Badge(authDisplay(auth))))
	switch auth {
	case provider.AuthNotInstalled:
		lines = append(lines, row("Action", "Install the Antigravity CLI (agy)"))
	case provider.AuthMissing:
		lines = append(lines, row("Action", "Run `agy login` manually"))
	case provider.AuthUnknown:
		lines = append(lines, row("Action", "Authentication could not be verified; check `agy login --status`"))
	}
	lines = append(lines, row("Account Mode", "Single Native Account"), row("Multi-Account", "NOT SUPPORTED"))
	level, reason := LevelUnknown, "not checked yet"
	if in.Quota != nil {
		level, reason = in.Quota.Level, in.Quota.UnavailableReason
		if level == "" {
			level = ViewLevel(*in.Quota)
		}
	}
	lines = append(lines, row("Quota", levelBadge(p, level)))
	if reason != "" && level != LevelAvailable {
		lines = append(lines, row("Reason", reason))
	}
	last := "never"
	if in.Quota != nil && !in.Quota.LastRefresh.IsZero() {
		last = in.Quota.LastRefresh.Local().Format("15:04:05")
	} else if !in.LastChecked.IsZero() {
		last = in.LastChecked.Local().Format("15:04:05")
	}
	lines = append(lines, row("Last Checked", last), p.Dim(rule))
	return lines
}
