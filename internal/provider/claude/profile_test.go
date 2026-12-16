package claude

import (
	"context"
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/provider/providertest"
)

func TestParseProfileAuth(t *testing.T) {
	now := time.Date(2026, 6, 1, 0, 0, 0, 0, time.UTC)
	dir := t.TempDir()
	other := t.TempDir()
	// JSON-quote paths: Windows temp dirs contain backslashes.
	q := func(s string) string {
		b, _ := json.Marshal(s)
		return string(b)
	}
	cases := []struct {
		name, json, expect string
		exit               int
		want               provider.AuthState
		verified           bool
	}{
		{"own login", `{"loggedIn":true,"authMethod":"claude.ai","configDirectory":` + q(dir) + `}`, dir, 0, provider.AuthOK, true},
		{"signed out", `{"loggedIn":false,"authMethod":"none","configDirectory":` + q(dir) + `}`, dir, 1, provider.AuthMissing, true},
		{"different dir", `{"loggedIn":true,"authMethod":"claude.ai","configDirectory":` + q(other) + `}`, dir, 0, provider.AuthNotIsolated, false},
		{"env token overrides profile", `{"loggedIn":true,"authMethod":"oauth_token","configDirectory":` + q(dir) + `}`, dir, 0, provider.AuthNotIsolated, true},
		{"api key overrides profile", `{"loggedIn":true,"authMethod":"api_key","configDirectory":` + q(dir) + `}`, dir, 0, provider.AuthNotIsolated, true},
		{"expired", `{"loggedIn":true,"authMethod":"claude.ai","configDirectory":` + q(dir) + `,"loginExpiresAt":"2026-01-01T00:00:00Z"}`, dir, 0, provider.AuthExpired, true},
		{"not yet expired", `{"loggedIn":true,"authMethod":"claude.ai","configDirectory":` + q(dir) + `,"loginExpiresAt":"2027-01-01T00:00:00Z"}`, dir, 0, provider.AuthOK, true},
		{"old cli without configDirectory", `{"loggedIn":true,"authMethod":"claude.ai"}`, dir, 0, provider.AuthOK, false},
		{"native login any method", `{"loggedIn":true,"authMethod":"oauth_token"}`, "", 0, provider.AuthOK, false},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			got := ParseProfileAuth([]byte(c.json), c.exit, c.expect, now)
			if got.State != c.want || got.DirVerified != c.verified {
				t.Fatalf("state=%s verified=%v detail=%q", got.State, got.DirVerified, got.Detail)
			}
			if c.name == "old cli without configDirectory" && !strings.Contains(got.Detail, "could not be confirmed") {
				t.Fatalf("missing unconfirmed-isolation detail: %q", got.Detail)
			}
		})
	}
}

func TestProfileAuthStatusWithFakeCLI(t *testing.T) {
	cp, _ := providertest.Install(t)
	dir := t.TempDir()
	env := append(os.Environ(), "CLAUDE_CONFIG_DIR="+dir)
	a := New(cp).WithEnv(env).(*Adapter)
	st, err := a.ProfileAuthStatus(context.Background(), dir)
	if err != nil || st.State != provider.AuthMissing {
		t.Fatalf("fresh profile: %+v %v", st, err)
	}
	os.WriteFile(filepath.Join(dir, ".fake-login"), []byte("ok"), 0o600)
	st, err = a.ProfileAuthStatus(context.Background(), dir)
	if err != nil || st.State != provider.AuthOK || !st.DirVerified || st.Method != ProfileAuthMethod {
		t.Fatalf("signed-in profile: %+v %v", st, err)
	}
	// The fake reports an email; it must never surface in the status.
	if strings.Contains(st.Detail, "@") {
		t.Fatalf("account email leaked into status detail: %q", st.Detail)
	}
}

func TestRateLimitEventParsed(t *testing.T) {
	p := &Parser{}
	line := `{"type":"rate_limit_event","rate_limit_info":{"status":"allowed_warning","resetsAt":1893456000,"rateLimitType":"seven_day","utilization":0.8},"session_id":"s1"}`
	evs := p.Line([]byte(line), false)
	if len(evs) != 1 || evs[0].Type != provider.EventRateLimit || evs[0].RateLimit == nil {
		t.Fatalf("events %+v", evs)
	}
	rl := evs[0].RateLimit
	if rl.Status != "allowed_warning" || rl.Window != "seven_day" || rl.UsedPct == nil || *rl.UsedPct != 80 {
		t.Fatalf("info %+v used=%v", rl, rl.UsedPct)
	}
	if rl.ResetAt == nil || rl.ResetAt.Unix() != 1893456000 {
		t.Fatalf("reset %v", rl.ResetAt)
	}
	// Missing utilization stays unknown rather than becoming 0%.
	evs = p.Line([]byte(`{"type":"rate_limit_event","rate_limit_info":{"status":"allowed"}}`), false)
	if len(evs) != 1 || evs[0].RateLimit.UsedPct != nil {
		t.Fatalf("unknown utilization must stay nil: %+v", evs)
	}
}
