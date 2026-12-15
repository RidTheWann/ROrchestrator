package provider

import (
	"context"
	"errors"
	"fmt"
	"regexp"
	"sort"
	"strings"
	"sync"
)

// This file defines the optional, capability-oriented adapter interfaces and
// the adapter registry. Provider is the only required interface; every
// interface below is optional. An adapter that does not implement one is
// reported as not supporting that feature, never as failing.
//
// Lifecycle of an adapter:
//
//  1. Registration   Registry.Register (validated, unique ID)
//  2. Initialization Initializer.Init (optional)
//  3. Environment    Provider.Detect (locate CLI, version, help-text capabilities)
//  4. Authentication Provider.AuthStatus (native CLI status command only)
//  5. Capabilities   CapabilityAssessor / ModelSelectionDescriber (optional)
//  6. Models         ModelLister.ListModels (optional; official CLI command only)
//  7. Execution      Provider.Execute
//  8. Usage          reported through Result.Usage and EventRateLimit
//  9. Shutdown       Closer.Close (optional)

// ModelInfo is one model as an adapter's native discovery reported it.
// Optional facts are nil or empty when the CLI did not report them; adapters
// must never fill them from a model's name or from undocumented sources.
type ModelInfo struct {
	ID          string `json:"id"`
	DisplayName string `json:"display_name,omitempty"`
	// Family is the model family exactly as the CLI reported it.
	Family string `json:"family,omitempty"`
	// Efforts are the reasoning-effort levels the CLI reports for the model.
	Efforts []string `json:"efforts,omitempty"`
	// DefaultEffort is the effort the CLI reports as the model's default.
	DefaultEffort string `json:"default_effort,omitempty"`
	// Default is true when the CLI marks the model as its default.
	Default         bool   `json:"default,omitempty"`
	ContextWindow   *int64 `json:"context_window,omitempty"`
	MaxOutputTokens *int64 `json:"max_output_tokens,omitempty"`
	// Capability flags reported by the CLI (nil = not reported).
	Reasoning   *bool `json:"reasoning,omitempty"`
	Coding      *bool `json:"coding,omitempty"`
	ToolCalling *bool `json:"tool_calling,omitempty"`
	Vision      *bool `json:"vision,omitempty"`
}

// ModelLister is implemented by adapters whose native CLI has an official
// command that lists the models available to the signed-in account.
type ModelLister interface {
	// ListModels runs the official discovery command. It returns an error
	// wrapping ErrUnsupported when the installed CLI version has no such
	// command, ErrAuth when the CLI is not signed in.
	ListModels(ctx context.Context) ([]ModelInfo, error)
	// ModelListSource names the command used ("agy models").
	ModelListSource() string
}

// ModelSelection describes how an installed CLI accepts model and effort
// choices. It is derived from detected Capabilities by the adapter, so
// generic routing code needs no provider-specific conditions.
type ModelSelection struct {
	// ModelFlag: the CLI accepts --model on each invocation.
	ModelFlag bool `json:"model_flag"`
	// ModelList: the CLI can list the models of the signed-in account.
	ModelList bool `json:"model_list"`
	// EffortFlag: the CLI accepts --effort.
	EffortFlag bool `json:"effort_flag"`
	// EffortLevels the CLI documents for --effort.
	EffortLevels []string `json:"effort_levels,omitempty"`
	// EffortPerModel: supported levels differ per model, so an effort is
	// sent automatically only when the model's own levels are known.
	EffortPerModel bool `json:"effort_per_model"`
	// Scope is where a model choice applies ("invocation").
	Scope string `json:"scope"`
	// DocumentedModels are model values the CLI's own help text names as
	// accepted (for example alias examples). They are not verified against
	// the signed-in account.
	DocumentedModels []string `json:"documented_models,omitempty"`
	// Note explains limits of model discovery for this CLI.
	Note string `json:"note,omitempty"`
}

// ModelSelectionDescriber is implemented by adapters to describe their
// model-selection capabilities.
type ModelSelectionDescriber interface {
	DescribeModelSelection(caps Capabilities) ModelSelection
}

// DefaultModelSelection derives a conservative ModelSelection from detected
// flags for adapters that do not implement ModelSelectionDescriber.
func DefaultModelSelection(caps Capabilities) ModelSelection {
	return ModelSelection{
		ModelFlag:    caps.Has("--model"),
		ModelList:    false,
		EffortFlag:   caps.Has("--effort"),
		EffortLevels: caps.EffortLevels,
		Scope:        "invocation",
	}
}

// SelectionOf returns the adapter's model-selection description, or the
// conservative default when p does not describe itself.
func SelectionOf(p Provider, caps Capabilities) ModelSelection {
	if d, ok := p.(ModelSelectionDescriber); ok && p != nil {
		return d.DescribeModelSelection(caps)
	}
	return DefaultModelSelection(caps)
}

// Initializer is implemented by adapters that need one-time preparation
// before Detect. Init must be idempotent and must not prompt the user.
type Initializer interface {
	Init(ctx context.Context) error
}

// Closer is implemented by adapters holding resources that must be released
// when ROrchestrator exits.
type Closer interface {
	Close() error
}

// Features lists which optional adapter interfaces an adapter implements.
type Features struct {
	EnvBinding           bool `json:"env_binding"`
	CapabilityAssessment bool `json:"capability_assessment"`
	ModelSelection       bool `json:"model_selection"`
	ModelListing         bool `json:"model_listing"`
	Initialization       bool `json:"initialization"`
	Cleanup              bool `json:"cleanup"`
}

// FeaturesOf reports the optional interfaces p implements.
func FeaturesOf(p Provider) Features {
	var f Features
	_, f.EnvBinding = p.(EnvBinder)
	_, f.CapabilityAssessment = p.(CapabilityAssessor)
	_, f.ModelSelection = p.(ModelSelectionDescriber)
	_, f.ModelListing = p.(ModelLister)
	_, f.Initialization = p.(Initializer)
	_, f.Cleanup = p.(Closer)
	return f
}

// AssessOf delegates to the adapter's CapabilityAssessor, or derives a
// conservative profile from detected flags.
func AssessOf(p Provider, caps Capabilities) CapabilityProfile {
	if a, ok := p.(CapabilityAssessor); ok && p != nil {
		return a.AssessCapabilities(caps)
	}
	return BasicCapabilityProfile(caps)
}

// Factory creates an adapter. path is the configured executable path ("" =
// search PATH for the CLI's default name).
type Factory struct {
	ID          string
	DisplayName string
	New         func(path string) Provider
}

// Registry errors.
var (
	ErrDuplicateAdapter = errors.New("adapter already registered")
	ErrInvalidAdapter   = errors.New("invalid adapter registration")
	ErrUnknownAdapter   = errors.New("unknown adapter")
)

var adapterIDRe = regexp.MustCompile(`^[a-z][a-z0-9-]{1,31}$`)

// Registry is an in-process, compiled-in adapter registry. It never loads
// code dynamically: adapters are Go packages registered at startup. The
// registry holds no credentials; authentication remains with each native
// CLI.
type Registry struct {
	mu        sync.RWMutex
	factories map[string]Factory
}

// NewRegistry returns an empty registry.
func NewRegistry() *Registry { return &Registry{factories: map[string]Factory{}} }

// Register validates and adds an adapter factory. IDs must be unique,
// lower-case and stable; the adapter's Name must equal its ID.
func (r *Registry) Register(f Factory) error {
	if !adapterIDRe.MatchString(f.ID) {
		return fmt.Errorf("%w: id %q must match %s", ErrInvalidAdapter, f.ID, adapterIDRe)
	}
	if f.New == nil {
		return fmt.Errorf("%w: %s has no constructor", ErrInvalidAdapter, f.ID)
	}
	p := f.New("")
	if p == nil {
		return fmt.Errorf("%w: %s constructor returned nil", ErrInvalidAdapter, f.ID)
	}
	if p.Name() != f.ID {
		return fmt.Errorf("%w: %s constructs an adapter named %q", ErrInvalidAdapter, f.ID, p.Name())
	}
	if f.DisplayName == "" {
		f.DisplayName = p.DisplayName()
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	if _, dup := r.factories[f.ID]; dup {
		return fmt.Errorf("%w: %s", ErrDuplicateAdapter, f.ID)
	}
	r.factories[f.ID] = f
	return nil
}

// MustRegister is Register for compiled-in adapters; it panics on a
// programming error such as a duplicate ID.
func (r *Registry) MustRegister(f Factory) {
	if err := r.Register(f); err != nil {
		panic(err)
	}
}

// Get returns the factory of id.
func (r *Registry) Get(id string) (Factory, error) {
	r.mu.RLock()
	defer r.mu.RUnlock()
	f, ok := r.factories[id]
	if !ok {
		return Factory{}, fmt.Errorf("%w: %s", ErrUnknownAdapter, id)
	}
	return f, nil
}

// IDs returns the registered adapter IDs, sorted.
func (r *Registry) IDs() []string {
	r.mu.RLock()
	defer r.mu.RUnlock()
	out := make([]string, 0, len(r.factories))
	for id := range r.factories {
		out = append(out, id)
	}
	sort.Strings(out)
	return out
}

// Instantiate constructs every registered adapter. pathFor returns the
// configured executable path of an adapter ID ("" for the default).
func (r *Registry) Instantiate(pathFor func(id string) string) map[string]Provider {
	out := map[string]Provider{}
	for _, id := range r.IDs() {
		f, _ := r.Get(id)
		path := ""
		if pathFor != nil {
			path = pathFor(id)
		}
		out[id] = f.New(path)
	}
	return out
}

// LifecycleOptions select the optional lifecycle stages to run.
type LifecycleOptions struct {
	CheckAuth  bool
	ListModels bool
}

// LifecycleReport is the outcome of running an adapter through its
// lifecycle up to (not including) execution.
type LifecycleReport struct {
	ID           string            `json:"id"`
	Features     Features          `json:"features"`
	InitErr      string            `json:"init_error,omitempty"`
	Installed    bool              `json:"installed"`
	Installation Installation      `json:"installation"`
	DetectErr    string            `json:"detect_error,omitempty"`
	Auth         AuthStatus        `json:"auth"`
	Profile      CapabilityProfile `json:"capability_profile"`
	Selection    ModelSelection    `json:"model_selection"`
	// ModelsStatus is supported | unsupported | failed | skipped.
	ModelsStatus string      `json:"models_status"`
	Models       []ModelInfo `json:"models,omitempty"`
	ModelsErr    string      `json:"models_error,omitempty"`
}

// RunLifecycle runs the initialization, detection, authentication,
// capability and (optionally) model-discovery stages of one adapter.
// Missing optional interfaces are reported, not treated as failures. The
// context bounds every stage.
func RunLifecycle(ctx context.Context, p Provider, opts LifecycleOptions) LifecycleReport {
	rep := LifecycleReport{ID: p.Name(), Features: FeaturesOf(p), Auth: AuthStatus{State: AuthUnknown}, ModelsStatus: "skipped"}
	if in, ok := p.(Initializer); ok {
		if err := in.Init(ctx); err != nil {
			rep.InitErr = err.Error()
			return rep
		}
	}
	inst, err := p.Detect(ctx)
	if err != nil {
		rep.DetectErr = err.Error()
		if errors.Is(err, ErrNotInstalled) {
			rep.Auth.State = AuthNotInstalled
		}
		return rep
	}
	rep.Installed, rep.Installation = true, inst
	rep.Profile = AssessOf(p, inst.Capabilities)
	rep.Selection = SelectionOf(p, inst.Capabilities)
	if opts.CheckAuth {
		if st, err := p.AuthStatus(ctx); err == nil {
			rep.Auth = st
		} else {
			rep.Auth = AuthStatus{State: AuthUnknown, Detail: err.Error()}
		}
	}
	if !opts.ListModels {
		return rep
	}
	l, ok := p.(ModelLister)
	if !ok || !rep.Selection.ModelList {
		rep.ModelsStatus = "unsupported"
		return rep
	}
	ms, err := l.ListModels(ctx)
	if err != nil {
		rep.ModelsErr = err.Error()
		rep.ModelsStatus = "failed"
		if errors.Is(err, ErrUnsupported) {
			rep.ModelsStatus = "unsupported"
		}
		return rep
	}
	rep.Models, rep.ModelsStatus = ms, "supported"
	return rep
}

// Initialize runs Init on every adapter that implements Initializer and
// returns the failures by adapter ID. An adapter whose initialization failed
// must not be used.
func Initialize(ctx context.Context, ps map[string]Provider) map[string]error {
	var errs map[string]error
	for id, p := range ps {
		in, ok := p.(Initializer)
		if !ok {
			continue
		}
		if err := in.Init(ctx); err != nil {
			if errs == nil {
				errs = map[string]error{}
			}
			errs[id] = err
		}
	}
	return errs
}

// Shutdown releases every adapter that implements Closer and joins errors.
func Shutdown(ps map[string]Provider) error {
	ids := make([]string, 0, len(ps))
	for id := range ps {
		ids = append(ids, id)
	}
	sort.Strings(ids)
	var errs []error
	for _, id := range ids {
		if c, ok := ps[id].(Closer); ok {
			if err := c.Close(); err != nil {
				errs = append(errs, fmt.Errorf("%s: %w", id, err))
			}
		}
	}
	return errors.Join(errs...)
}

// IsSessionNotFound reports whether provider output says the native session
// or conversation being resumed does not exist (anymore).
func IsSessionNotFound(text string) bool {
	l := strings.ToLower(text)
	return containsAny(l, "no conversation found", "conversation not found", "session not found",
		"no session found", "unknown conversation", "unknown session", "invalid session id", "invalid conversation")
}
