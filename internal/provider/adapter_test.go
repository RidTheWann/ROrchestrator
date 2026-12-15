package provider

import (
	"context"
	"errors"
	"fmt"
	"strings"
	"sync"
	"testing"
	"time"
)

// fakeAdapter is a minimal in-process adapter used to exercise the adapter
// architecture without any native CLI.
type fakeAdapter struct {
	id         string
	detectErr  error
	listErr    error
	models     []ModelInfo
	initCalls  int
	closeCalls int
	closeErr   error
	mu         sync.Mutex
}

func (f *fakeAdapter) Name() string        { return f.id }
func (f *fakeAdapter) DisplayName() string { return "Fake " + f.id }
func (f *fakeAdapter) Detect(ctx context.Context) (Installation, error) {
	if err := ctx.Err(); err != nil {
		return Installation{}, err
	}
	if f.detectErr != nil {
		return Installation{}, f.detectErr
	}
	return Installation{Path: "/fake/" + f.id, Version: "1.0.0", Capabilities: Capabilities{
		Flags: map[string]bool{"--model": true, "--effort": true}, StreamJSON: true, ModelsCommand: true, EffortLevels: []string{"low", "high"}}}, nil
}
func (f *fakeAdapter) AuthStatus(context.Context) (AuthStatus, error) {
	return AuthStatus{State: AuthOK}, nil
}
func (f *fakeAdapter) Execute(ctx context.Context, req TaskRequest) (<-chan Event, error) {
	ch := make(chan Event, 2)
	go func() {
		defer close(ch)
		select {
		case <-ctx.Done():
			ch <- Event{Type: EventError, Err: ctx.Err()}
		case <-time.After(5 * time.Millisecond):
			ch <- Event{Type: EventResult, Result: &Result{Text: "ok: " + req.Model}}
		}
	}()
	return ch, nil
}

// lister adds the optional model-listing and lifecycle interfaces.
type lister struct{ *fakeAdapter }

func (l lister) ListModels(ctx context.Context) ([]ModelInfo, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	return l.models, l.listErr
}
func (l lister) ModelListSource() string { return "fake models" }
func (l lister) DescribeModelSelection(c Capabilities) ModelSelection {
	return ModelSelection{ModelFlag: true, ModelList: c.ModelsCommand, EffortFlag: true, EffortLevels: c.EffortLevels, EffortPerModel: true, Scope: "invocation"}
}
func (l lister) Init(context.Context) error {
	l.mu.Lock()
	defer l.mu.Unlock()
	l.initCalls++
	return nil
}
func (l lister) Close() error {
	l.mu.Lock()
	defer l.mu.Unlock()
	l.closeCalls++
	return l.closeErr
}

func TestRegistryRegistrationRules(t *testing.T) {
	r := NewRegistry()
	mk := func(id string) Factory {
		return Factory{ID: id, New: func(string) Provider { return &fakeAdapter{id: id} }}
	}
	if err := r.Register(mk("alpha")); err != nil {
		t.Fatal(err)
	}
	if err := r.Register(mk("alpha")); !errors.Is(err, ErrDuplicateAdapter) {
		t.Fatalf("duplicate id accepted: %v", err)
	}
	for _, bad := range []string{"", "A", "has space", "x", "../etc", strings.Repeat("a", 40)} {
		if err := r.Register(mk(bad)); !errors.Is(err, ErrInvalidAdapter) {
			t.Fatalf("invalid id %q accepted: %v", bad, err)
		}
	}
	if err := r.Register(Factory{ID: "nilctor"}); !errors.Is(err, ErrInvalidAdapter) {
		t.Fatalf("nil constructor accepted: %v", err)
	}
	mismatch := Factory{ID: "beta", New: func(string) Provider { return &fakeAdapter{id: "gamma"} }}
	if err := r.Register(mismatch); !errors.Is(err, ErrInvalidAdapter) {
		t.Fatalf("name mismatch accepted: %v", err)
	}
	if _, err := r.Get("nope"); !errors.Is(err, ErrUnknownAdapter) {
		t.Fatalf("unknown adapter: %v", err)
	}
	if err := r.Register(mk("beta")); err != nil {
		t.Fatal(err)
	}
	if fmt.Sprint(r.IDs()) != "[alpha beta]" {
		t.Fatalf("ids %v", r.IDs())
	}
	paths := map[string]string{}
	ps := r.Instantiate(func(id string) string { paths[id] = "/bin/" + id; return paths[id] })
	if len(ps) != 2 || ps["beta"].Name() != "beta" || len(paths) != 2 {
		t.Fatalf("instantiate: %v", ps)
	}
	f, _ := r.Get("alpha")
	if f.DisplayName != "Fake alpha" {
		t.Fatalf("display name default: %q", f.DisplayName)
	}
}

func TestOptionalCapabilityInterfaces(t *testing.T) {
	plain := &fakeAdapter{id: "plain"}
	if f := FeaturesOf(plain); f != (Features{}) {
		t.Fatalf("plain adapter features: %+v", f)
	}
	full := lister{&fakeAdapter{id: "full"}}
	f := FeaturesOf(full)
	if !f.ModelListing || !f.ModelSelection || !f.Initialization || !f.Cleanup || f.EnvBinding || f.CapabilityAssessment {
		t.Fatalf("full adapter features: %+v", f)
	}
	caps := Capabilities{Flags: map[string]bool{"--model": true}, ModelsCommand: true}
	if sel := SelectionOf(plain, caps); sel.ModelList || !sel.ModelFlag || sel.EffortPerModel {
		t.Fatalf("default selection must be conservative: %+v", sel)
	}
	if sel := SelectionOf(full, caps); !sel.ModelList || !sel.EffortPerModel {
		t.Fatalf("declared selection: %+v", sel)
	}
	if p := AssessOf(plain, caps); !p.Detected || !p.ModelSelection {
		t.Fatalf("basic profile: %+v", p)
	}
}

func TestLifecycle(t *testing.T) {
	ctx := context.Background()
	a := &fakeAdapter{id: "full", models: []ModelInfo{{ID: "m1"}}}
	full := lister{a}
	rep := RunLifecycle(ctx, full, LifecycleOptions{CheckAuth: true, ListModels: true})
	if !rep.Installed || rep.Auth.State != AuthOK || rep.ModelsStatus != "supported" || len(rep.Models) != 1 || a.initCalls != 1 {
		t.Fatalf("lifecycle: %+v", rep)
	}
	// Missing optional interfaces are reported, not fatal.
	rep = RunLifecycle(ctx, &fakeAdapter{id: "plain"}, LifecycleOptions{CheckAuth: true, ListModels: true})
	if !rep.Installed || rep.ModelsStatus != "unsupported" || rep.ModelsErr != "" {
		t.Fatalf("plain lifecycle: %+v", rep)
	}
	// Error classification propagates.
	a.listErr = fmt.Errorf("%w: no models command", ErrUnsupported)
	if rep = RunLifecycle(ctx, full, LifecycleOptions{ListModels: true}); rep.ModelsStatus != "unsupported" {
		t.Fatalf("unsupported listing: %+v", rep)
	}
	a.listErr = fmt.Errorf("%w: not signed in", ErrAuth)
	if rep = RunLifecycle(ctx, full, LifecycleOptions{ListModels: true}); rep.ModelsStatus != "failed" || !strings.Contains(rep.ModelsErr, "not signed in") {
		t.Fatalf("failed listing: %+v", rep)
	}
	missing := &fakeAdapter{id: "gone", detectErr: fmt.Errorf("%w: gone", ErrNotInstalled)}
	if rep = RunLifecycle(ctx, missing, LifecycleOptions{CheckAuth: true}); rep.Installed || rep.Auth.State != AuthNotInstalled {
		t.Fatalf("not installed: %+v", rep)
	}
	// Cancellation stops the lifecycle.
	cctx, cancel := context.WithCancel(ctx)
	cancel()
	if rep = RunLifecycle(cctx, full, LifecycleOptions{ListModels: true}); rep.Installed || rep.DetectErr == "" {
		t.Fatalf("canceled lifecycle: %+v", rep)
	}
	// Shutdown closes adapters implementing Closer and joins errors.
	a.closeErr = errors.New("busy")
	err := Shutdown(map[string]Provider{"full": full, "plain": &fakeAdapter{id: "plain"}})
	if a.closeCalls != 1 || err == nil || !strings.Contains(err.Error(), "full: busy") {
		t.Fatalf("shutdown: calls=%d err=%v", a.closeCalls, err)
	}
}

func TestFakeAdapterExecutionAndCancellation(t *testing.T) {
	p := &fakeAdapter{id: "exec"}
	ch, err := p.Execute(context.Background(), TaskRequest{Model: "m1"})
	if err != nil {
		t.Fatal(err)
	}
	res, err := Collect(ch, nil)
	if err != nil || res.Text != "ok: m1" {
		t.Fatalf("execute: %+v %v", res, err)
	}
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	ch, _ = p.Execute(ctx, TaskRequest{})
	if _, err := Collect(ch, nil); !errors.Is(err, context.Canceled) {
		t.Fatalf("cancellation not propagated: %v", err)
	}
}

func TestParseDocumentedModels(t *testing.T) {
	help := `Options:
  --model <model>   Model for the current session. Provide an alias for the latest model (e.g. 'sonnet' or 'opus')
                    or a model's full name (e.g. 'claude-sonnet-4-6').
  --effort <level>  Effort level`
	if got := fmt.Sprint(ParseDocumentedModels(help)); got != "[sonnet opus claude-sonnet-4-6]" {
		t.Fatalf("documented models: %s", got)
	}
	if got := ParseDocumentedModels("  --model <model>   Model for the current session.\n"); len(got) != 0 {
		t.Fatalf("nothing documented must yield nothing: %v", got)
	}
}

func TestIsSessionNotFound(t *testing.T) {
	if !IsSessionNotFound("Error: No conversation found with session ID: abc") || IsSessionNotFound("rate limit") {
		t.Fatal("session-not-found classification")
	}
}

// initFake adds only Init, failing with initErr.
type initFake struct {
	*fakeAdapter
	initErr error
	inits   int
}

func (f *initFake) Init(context.Context) error { f.inits++; return f.initErr }

func TestInitializeReportsFailuresByAdapter(t *testing.T) {
	ok := &initFake{fakeAdapter: &fakeAdapter{id: "ok"}}
	bad := &initFake{fakeAdapter: &fakeAdapter{id: "bad"}, initErr: errors.New("boom")}
	errs := Initialize(context.Background(), map[string]Provider{"ok": ok, "bad": bad, "plain": &fakeAdapter{id: "plain"}})
	if ok.inits != 1 || bad.inits != 1 {
		t.Fatalf("Init calls ok=%d bad=%d", ok.inits, bad.inits)
	}
	if len(errs) != 1 || errs["bad"] == nil || errs["ok"] != nil {
		t.Fatalf("errors %v", errs)
	}
}
