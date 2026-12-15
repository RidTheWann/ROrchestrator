package antigravity

import (
	"context"
	"errors"
	"strings"
	"testing"

	"github.com/RidTheWann/ROrchestrator/internal/provider"
	"github.com/RidTheWann/ROrchestrator/internal/provider/providertest"
)

func TestParseUsageFixture(t *testing.T) {
	rep, err := ParseUsage([]byte(providertest.AgyUsageFixture))
	if err != nil {
		t.Fatal(err)
	}
	if len(rep.Groups) != 2 {
		t.Fatalf("groups %+v", rep.Groups)
	}
	g := rep.Groups[0]
	if g.Name != "Gemini Pro" || len(g.Models) != 2 || g.RemainingPct == nil || *g.RemainingPct != 25 || g.ResetAt == nil || !g.Recognized {
		t.Fatalf("group %+v", g)
	}
}

func TestParseUsageShapes(t *testing.T) {
	cases := map[string]struct {
		doc       string
		name      string
		remaining float64
	}{
		"map of groups, percent": {`{"Gemini Pro":{"remainingPercent":40,"resetsAt":"2030-01-01T00:00:00Z"}}`, "Gemini Pro", 40},
		"used fraction":          {`[{"label":"Claude","usedFraction":0.75}]`, "Claude", -2},
		"counts only":            {`{"models":[{"name":"flash","remaining":3,"limit":10}]}`, "flash", -1},
	}
	for name, c := range cases {
		t.Run(name, func(t *testing.T) {
			rep, err := ParseUsage([]byte(c.doc))
			if err != nil || len(rep.Groups) != 1 {
				t.Fatalf("%+v %v", rep, err)
			}
			g := rep.Groups[0]
			if g.Name != c.name {
				t.Fatalf("name %q", g.Name)
			}
			if c.remaining == -2 && (g.UsedPct == nil || *g.UsedPct != 75) {
				t.Fatalf("used %v", g.UsedPct)
			}
			if c.remaining >= 0 && (g.RemainingPct == nil || *g.RemainingPct != c.remaining) {
				t.Fatalf("remaining %v", g.RemainingPct)
			}
			if c.remaining == -1 && (g.Remaining == nil || *g.Remaining != 3 || g.Limit == nil || *g.Limit != 10) {
				t.Fatalf("counts %+v", g)
			}
		})
	}
}

func TestParseUsageUnknownShapeIsAnError(t *testing.T) {
	for _, doc := range []string{`{"foo":1}`, `[]`, `{"plan":"pro","tier":"x"}`} {
		if _, err := ParseUsage([]byte(doc)); err == nil {
			t.Fatalf("unrecognized document %s must not produce quota", doc)
		}
	}
	if _, err := ParseUsage([]byte("not json")); err == nil {
		t.Fatal("garbage accepted")
	}
}

func TestUsageWithFakeCLI(t *testing.T) {
	_, ap := providertest.Install(t)
	rep, err := New(ap).Usage(context.Background())
	if err != nil || len(rep.Groups) != 2 {
		t.Fatalf("%+v %v", rep, err)
	}
	t.Setenv("FAKE_SCENARIO", "usage_api_key")
	if _, err := New(ap).Usage(context.Background()); !errors.Is(err, ErrUsageAPIKey) {
		t.Fatalf("api key error not classified: %v", err)
	}
}

func TestUsageSupportAndVersions(t *testing.T) {
	if CompareVersions("1.5.22", "1.5.9") != 1 || CompareVersions("1.5.22", "1.5.22") != 0 || CompareVersions("1.4", "1.5.22") != -1 {
		t.Fatal("version compare")
	}
	if CompareVersions("v1.6.0-beta.1", "1.5.22") != 1 {
		t.Fatal("prefix/suffix handling")
	}
	if ok, _ := UsageSupport(provider.Installation{Version: "1.5.9"}, ""); ok {
		t.Fatal("old version reported as supporting usage")
	}
	if ok, _ := UsageSupport(provider.Installation{Version: "1.5.22"}, ""); !ok {
		t.Fatal("1.5.22 must support usage")
	}
	if ok, why := UsageSupport(provider.Installation{}, ""); ok || why != "unknown" {
		t.Fatalf("unknown version: %v %q", ok, why)
	}
	if ok, _ := UsageSupport(provider.Installation{Version: "1.0.0"}, "Commands: login, logout, usage, help"); !ok {
		t.Fatal("help listing must count")
	}
}

func TestIsolationNeverClaimed(t *testing.T) {
	caps := ParseCapabilities(providertest.AgyHelp)
	if ok, _ := IsolationSupport(caps); ok {
		t.Fatal("isolation claimed")
	}
	if caps.Flags == nil {
		caps.Flags = map[string]bool{}
	}
	caps.Flags["--profile"] = true
	ok, detail := IsolationSupport(caps)
	if ok || !strings.Contains(detail, "not verified") && !strings.Contains(detail, "has not verified") {
		t.Fatalf("unverified flag must not enable isolation: %v %q", ok, detail)
	}
}
