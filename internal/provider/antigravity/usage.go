package antigravity

import (
	"context"
	"encoding/json"
	"fmt"
	"sort"
	"strconv"
	"strings"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/procexec"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
)

// UsageMinVersion is the first Antigravity CLI release documented to provide
// `agy usage --json`.
const UsageMinVersion = "1.5.22"

// UsageSupport reports whether the installed CLI is expected to support
// `agy usage`. A command list in the help text that names "usage" counts
// as support; otherwise the version decides. An unknown version is
// reported as "unknown" so the caller may still try the command once.
//
// help may be empty: the command list detected from `agy --help` is kept in
// inst.Capabilities, so callers need not run the help command again.
func UsageSupport(inst provider.Installation, help string) (supported bool, reason string) {
	if inst.Capabilities.UsageCommand || commandListed(help, "usage") {
		return true, "listed in agy --help"
	}
	v := inst.Version
	if v == "" || v == "unknown" {
		return false, "unknown"
	}
	if CompareVersions(v, UsageMinVersion) >= 0 {
		return true, "agy " + v
	}
	return false, fmt.Sprintf("agy %s is older than %s, which introduced `agy usage`", v, UsageMinVersion)
}

// commandListed reports whether help lists name as a subcommand (in a
// "Commands:" line or as an indented command entry).
func commandListed(help, name string) bool {
	for _, l := range strings.Split(help, "\n") {
		t := strings.TrimSpace(l)
		lt := strings.ToLower(t)
		if strings.HasPrefix(lt, "commands:") {
			for _, f := range strings.FieldsFunc(lt[len("commands:"):], func(r rune) bool { return r == ',' || r == ' ' }) {
				if f == name {
					return true
				}
			}
		}
		if strings.HasPrefix(lt, name+" ") && strings.HasPrefix(l, " ") {
			return true
		}
	}
	return false
}

// CompareVersions compares dotted numeric versions (pre-release suffixes
// are ignored). It returns -1, 0 or 1.
func CompareVersions(a, b string) int {
	pa, pb := splitVersion(a), splitVersion(b)
	for i := 0; i < 3; i++ {
		if pa[i] != pb[i] {
			if pa[i] < pb[i] {
				return -1
			}
			return 1
		}
	}
	return 0
}

func splitVersion(v string) [3]int {
	var out [3]int
	v = strings.TrimPrefix(strings.TrimSpace(v), "v")
	if i := strings.IndexAny(v, "-+ "); i >= 0 {
		v = v[:i]
	}
	for i, part := range strings.SplitN(v, ".", 3) {
		n, _ := strconv.Atoi(part)
		out[i] = n
	}
	return out
}

// QuotaGroup is one quota pool exactly as `agy usage --json` reported it.
// Pointers are nil when the field was absent; nothing is estimated.
type QuotaGroup struct {
	Name         string     `json:"name"`
	Models       []string   `json:"models,omitempty"`
	RemainingPct *float64   `json:"remaining_pct,omitempty"`
	UsedPct      *float64   `json:"used_pct,omitempty"`
	Remaining    *float64   `json:"remaining,omitempty"`
	Limit        *float64   `json:"limit,omitempty"`
	ResetAt      *time.Time `json:"reset_at,omitempty"`
	// Recognized is false when the entry had none of the quota fields
	// ROrchestrator understands; it is listed but never shown as a value.
	Recognized bool `json:"recognized"`
}

// UsageReport is the parsed output of `agy usage --json`.
type UsageReport struct {
	Groups []QuotaGroup `json:"groups"`
}

// ErrUsageAPIKey is returned when agy reports that usage is unavailable
// because it is authenticated with a Gemini API key.
var ErrUsageAPIKey = fmt.Errorf("%w: `agy usage` is not available with Gemini API key authentication", provider.ErrUnsupported)

// Usage runs `agy usage --json` in the adapter's environment.
func (a *Adapter) Usage(ctx context.Context) (UsageReport, error) {
	p, err := a.path()
	if err != nil {
		return UsageReport{}, err
	}
	r, err := procexec.Run(ctx, procexec.Spec{Path: p, Args: []string{"usage", "--json"}, Env: a.env(),
		Timeout: 20 * time.Second, KillGrace: time.Second, MaxStdout: 1 << 20, MaxStderr: 32 << 10})
	if err != nil {
		return UsageReport{}, fmt.Errorf("agy usage: %w", err)
	}
	if r.ExitCode != 0 {
		msg := strings.ToLower(string(r.Stderr) + " " + string(r.Stdout))
		switch {
		case strings.Contains(msg, "api key") || strings.Contains(msg, "api_key"):
			return UsageReport{}, ErrUsageAPIKey
		case strings.Contains(msg, "unknown command") || strings.Contains(msg, "unrecognized") || strings.Contains(msg, "no such command"):
			return UsageReport{}, fmt.Errorf("%w: this agy version has no `usage` command", provider.ErrUnsupported)
		case strings.Contains(msg, "not logged in") || strings.Contains(msg, "login") || strings.Contains(msg, "sign in"):
			return UsageReport{}, fmt.Errorf("%w: agy is not signed in", provider.ErrAuth)
		}
		return UsageReport{}, fmt.Errorf("agy usage exited %d", r.ExitCode)
	}
	return ParseUsage(r.Stdout)
}

// ParseUsage parses `agy usage --json`. The parser is deliberately strict
// about values: it accepts only explicitly named fields (see fieldNames) and
// leaves everything else unreported rather than guessing. Quota pools are
// kept as the CLI groups them, so models that share a pool are not shown as
// if each had its own limit.
func ParseUsage(b []byte) (UsageReport, error) {
	var root any
	if err := json.Unmarshal(b, &root); err != nil {
		return UsageReport{}, fmt.Errorf("parse agy usage output: %w", err)
	}
	var rep UsageReport
	collect(root, "", &rep, 0)
	if len(rep.Groups) == 0 {
		return rep, fmt.Errorf("agy usage output contained no quota entries ROrchestrator recognizes")
	}
	return rep, nil
}

var (
	nameKeys        = []string{"displayName", "display_name", "label", "modelGroup", "model_group", "group", "quotaGroup", "quota_group", "name", "model", "modelName", "model_name", "id"}
	modelsKeys      = []string{"models", "modelNames", "model_names", "modelIds", "model_ids"}
	remainFracKeys  = []string{"remainingFraction", "remaining_fraction"}
	remainPctKeys   = []string{"remainingPercent", "remaining_percent", "remainingPercentage", "remaining_percentage", "percentRemaining", "percent_remaining"}
	usedFracKeys    = []string{"usedFraction", "used_fraction"}
	usedPctKeys     = []string{"usedPercent", "used_percent", "usedPercentage", "used_percentage", "percentUsed", "percent_used"}
	remainCountKeys = []string{"remaining", "remainingCount", "remaining_count", "remainingRequests", "remaining_requests"}
	limitKeys       = []string{"limit", "quota", "total", "max", "limitCount", "limit_count"}
	resetKeys       = []string{"resetTime", "reset_time", "resetsAt", "resets_at", "resetAt", "reset_at", "nextReset", "next_reset"}
)

// collect walks the document. An object becomes a quota group when it
// carries at least one recognized quota field; otherwise its children are
// searched (bounded depth). Object keys of a map-of-groups are used as the
// group name when the group has none of its own.
func collect(v any, key string, rep *UsageReport, depth int) {
	if depth > 6 {
		return
	}
	switch x := v.(type) {
	case []any:
		for _, it := range x {
			collect(it, key, rep, depth+1)
		}
	case map[string]any:
		if g, ok := groupFrom(x, key); ok {
			rep.Groups = append(rep.Groups, g)
			return
		}
		keys := make([]string, 0, len(x))
		for k := range x {
			keys = append(keys, k)
		}
		sort.Strings(keys)
		for _, k := range keys {
			collect(x[k], k, rep, depth+1)
		}
	}
}

func groupFrom(m map[string]any, key string) (QuotaGroup, bool) {
	g := QuotaGroup{}
	if f := firstNum(m, remainFracKeys); f != nil && *f >= 0 && *f <= 1 {
		v := *f * 100
		g.RemainingPct = &v
	}
	if g.RemainingPct == nil {
		if f := firstNum(m, remainPctKeys); f != nil && *f >= 0 && *f <= 100 {
			g.RemainingPct = f
		}
	}
	if f := firstNum(m, usedFracKeys); f != nil && *f >= 0 {
		v := *f * 100
		g.UsedPct = &v
	} else if f := firstNum(m, usedPctKeys); f != nil && *f >= 0 {
		g.UsedPct = f
	}
	g.Remaining = firstNum(m, remainCountKeys)
	g.Limit = firstNum(m, limitKeys)
	if g.RemainingPct == nil && g.Remaining != nil && g.Limit != nil && *g.Limit > 0 {
		v := *g.Remaining / *g.Limit * 100
		if v >= 0 && v <= 100 {
			g.RemainingPct = &v
		}
	}
	g.ResetAt = firstTime(m, resetKeys)
	g.Recognized = g.RemainingPct != nil || g.UsedPct != nil || g.Remaining != nil
	if !g.Recognized {
		return g, false
	}
	g.Name = firstString(m, nameKeys)
	if g.Name == "" {
		g.Name = key
	}
	if g.Name == "" {
		g.Name = "quota"
	}
	for _, k := range modelsKeys {
		if arr, ok := m[k].([]any); ok {
			for _, it := range arr {
				switch y := it.(type) {
				case string:
					g.Models = append(g.Models, y)
				case map[string]any:
					if s := firstString(y, nameKeys); s != "" {
						g.Models = append(g.Models, s)
					}
				}
			}
			break
		}
	}
	return g, true
}

func firstNum(m map[string]any, keys []string) *float64 {
	for _, k := range keys {
		switch v := m[k].(type) {
		case float64:
			x := v
			return &x
		case string:
			if f, err := strconv.ParseFloat(strings.TrimSuffix(strings.TrimSpace(v), "%"), 64); err == nil {
				return &f
			}
		}
	}
	return nil
}

func firstString(m map[string]any, keys []string) string {
	for _, k := range keys {
		if v, ok := m[k].(string); ok && strings.TrimSpace(v) != "" {
			return strings.TrimSpace(v)
		}
	}
	return ""
}

func firstTime(m map[string]any, keys []string) *time.Time {
	for _, k := range keys {
		switch v := m[k].(type) {
		case string:
			for _, layout := range []string{time.RFC3339Nano, time.RFC3339, "2006-01-02 15:04:05Z07:00", "2006-01-02T15:04:05"} {
				if t, err := time.Parse(layout, v); err == nil {
					t = t.UTC()
					return &t
				}
			}
		case float64:
			if v > 0 {
				sec := int64(v)
				if v > 1e12 { // milliseconds
					sec = int64(v / 1000)
				}
				t := time.Unix(sec, 0).UTC()
				return &t
			}
		}
	}
	return nil
}

// IsolationSupport describes whether this agy installation documents a way
// to keep several accounts signed in independently. No released agy version
// is known to ROrchestrator to offer one: authentication is a single login
// shared by every Antigravity surface and stored in the operating system's
// credential facility. A profile-like flag found in help text is reported
// but not used until its behavior is verified and supported here.
func IsolationSupport(caps provider.Capabilities) (supported bool, detail string) {
	for _, f := range []string{"--profile", "--account", "--user-data-dir", "--config-dir"} {
		if caps.Has(f) {
			return false, fmt.Sprintf("agy lists %s, but ROrchestrator has not verified that it isolates sign-ins, so it is not used", f)
		}
	}
	return false, "agy documents one shared sign-in (agy login / agy logout) and no per-profile authentication"
}
