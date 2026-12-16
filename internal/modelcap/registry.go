package modelcap

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"sync"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
	"github.com/RidTheWann/ROrchestrator/internal/provider"
)

const (
	schemaName = "rorch.models"
	// schemaVersion 2 stores capability snapshots and observations.
	// Version 1 (v0.8 model catalogs) is migrated on read.
	schemaVersion = 2

	maxObservedPerKey = 200
)

// Registry errors.
var (
	ErrDuplicateModel = errors.New("model already registered")
	ErrInvalidModel   = errors.New("invalid model record")
	ErrUnknownModel   = errors.New("model not registered")
)

type document struct {
	Snapshots map[string]*Snapshot `json:"snapshots"`
	// Observations are keyed by identity, then lower-case model ID.
	Observations map[string]map[string]*Observation `json:"observations,omitempty"`
}

// Registry is the thread-safe model capability registry. It is backed by a
// local JSON cache (never uploaded anywhere); "" keeps it in memory. Writes
// re-read the file under a cross-process lock, so concurrent ROrchestrator
// processes do not overwrite each other's discoveries and observations.
type Registry struct {
	mu   sync.RWMutex
	path string
	doc  document
	// Now is the clock (tests inject a fixed time). Set it before the
	// registry is shared, or use SetNow.
	Now func() time.Time
}

// SetNow replaces the clock; safe while the registry is in use.
func (r *Registry) SetNow(now func() time.Time) {
	r.mu.Lock()
	r.Now = now
	r.mu.Unlock()
}

// Lock timing of cache writes: a write waits this long for another process
// and takes over a lock file abandoned for longer than lockStale.
const (
	lockWait  = 3 * time.Second
	lockStale = 30 * time.Second
)

// NewMemory returns an empty in-memory registry.
func NewMemory() *Registry { return Open("") }

// Open loads the registry cache at path, migrating a v1 model catalog. A
// missing, corrupt or newer-format file yields an empty registry: the cache
// is rebuilt by the next discovery.
func Open(path string) *Registry {
	r := &Registry{path: path, doc: emptyDoc()}
	if path == "" {
		return r
	}
	if d, ok := loadDoc(path); ok {
		r.doc = d
	}
	return r
}

// loadDoc reads the cache file. JSON null entries (a hand-edited or
// truncated file) are dropped rather than trusted.
func loadDoc(path string) (document, bool) {
	var raw struct {
		document
		Entries map[string]*v1Catalog `json:"entries"`
	}
	ver, err := fsutil.ReadVersionedJSON(path, schemaName, schemaVersion, &raw)
	if err != nil {
		return document{}, false
	}
	d := emptyDoc()
	switch ver {
	case 1:
		d = migrateV1(raw.Entries)
	default:
		for k, s := range raw.Snapshots {
			if s != nil {
				d.Snapshots[k] = s
			}
		}
		for k, byModel := range raw.Observations {
			clean := map[string]*Observation{}
			for id, o := range byModel {
				if o != nil {
					clean[id] = o
				}
			}
			if len(clean) > 0 {
				d.Observations[k] = clean
			}
		}
	}
	for _, s := range d.Snapshots {
		for i := range s.Models {
			s.Models[i].normalize()
		}
	}
	return d, true
}

// beginWrite takes the cache file's cross-process lock and reloads the
// document from it so the caller's change applies to the latest state. The
// caller holds r.mu. It returns the release function and whether the
// change may be saved (false when the lock could not be taken: the change
// then stays in this process only).
func (r *Registry) beginWrite() (func(), bool) {
	if r.path == "" {
		return func() {}, true
	}
	if fi, err := os.Lstat(r.path); err == nil && fi.Mode()&os.ModeSymlink != 0 {
		return func() {}, false
	}
	if err := os.MkdirAll(filepath.Dir(r.path), 0o700); err != nil {
		return func() {}, false
	}
	unlock, err := fsutil.Lock(context.Background(), r.path+".lock", lockWait, lockStale)
	if err != nil {
		return func() {}, false
	}
	if d, ok := loadDoc(r.path); ok {
		r.doc = d
	}
	return unlock, true
}

func emptyDoc() document {
	return document{Snapshots: map[string]*Snapshot{}, Observations: map[string]map[string]*Observation{}}
}

// v1Catalog is the v0.8 models.json entry.
type v1Catalog struct {
	Key    string `json:"key"`
	Models []struct {
		ID      string   `json:"id"`
		Name    string   `json:"name"`
		Tier    string   `json:"tier"`
		Efforts []string `json:"efforts"`
		Default bool     `json:"default"`
	} `json:"models"`
	CheckedAt time.Time `json:"checked_at"`
	Source    string    `json:"source"`
	Error     string    `json:"error"`
	Added     []string  `json:"added"`
	Removed   []string  `json:"removed"`
}

// migrateV1 converts v0.8 catalogs. Only facts v1 recorded are carried
// over; every capability v1 did not record stays unknown.
func migrateV1(entries map[string]*v1Catalog) document {
	d := emptyDoc()
	for key, c := range entries {
		if c == nil {
			continue
		}
		prov := key
		if i := strings.Index(key, "/"); i > 0 {
			prov = key[:i]
		}
		s := &Snapshot{Key: key, Provider: prov, Source: c.Source, CheckedAt: c.CheckedAt, Error: c.Error, Added: c.Added, Removed: c.Removed}
		for _, m := range c.Models {
			nm := Model{ID: m.ID, Provider: prov, DisplayName: m.Name, Tier: m.Tier, TierSource: TierHeuristic,
				Default: m.Default, Availability: AvailListed, Source: c.Source, LastUpdated: c.CheckedAt}
			if len(m.Efforts) > 0 {
				nm.SupportedEfforts, nm.EffortSource = m.Efforts, "model"
				nm.Reasoning = Supported
				nm.Sources = map[string]string{"reasoning": c.Source + " (effort levels)"}
			}
			nm.normalize()
			s.Models = append(s.Models, nm)
		}
		d.Snapshots[key] = s
	}
	return d
}

func (r *Registry) now() time.Time {
	if r.Now != nil {
		return r.Now()
	}
	return time.Now()
}

// save persists the document; the caller holds r.mu.
func (r *Registry) save() {
	if r.path == "" {
		return
	}
	if fi, err := os.Lstat(r.path); err == nil && fi.Mode()&os.ModeSymlink != 0 {
		return
	}
	_ = fsutil.WriteVersionedJSON(r.path, schemaName, schemaVersion, r.doc)
}

// Snapshot returns a copy of the latest snapshot of key (nil when never
// discovered), marked stale when older than ttl.
func (r *Registry) Snapshot(key string, ttl time.Duration) *Snapshot {
	r.mu.RLock()
	defer r.mu.RUnlock()
	s := r.doc.Snapshots[key].clone()
	if s == nil {
		return nil
	}
	s.Stale = s.Stale || (ttl > 0 && r.now().Sub(s.CheckedAt) > ttl)
	return s
}

// Keys returns the identities with a snapshot, sorted.
func (r *Registry) Keys() []string {
	r.mu.RLock()
	defer r.mu.RUnlock()
	out := make([]string, 0, len(r.doc.Snapshots))
	for k := range r.doc.Snapshots {
		out = append(out, k)
	}
	sort.Strings(out)
	return out
}

// Invalidate drops the snapshot of key so the next discovery runs the CLI.
func (r *Registry) Invalidate(key string) {
	r.mu.Lock()
	defer r.mu.Unlock()
	release, ok := r.beginWrite()
	defer release()
	if _, found := r.doc.Snapshots[key]; found {
		delete(r.doc.Snapshots, key)
		if ok {
			r.save()
		}
	}
}

// ListFunc runs an adapter's official model discovery.
type ListFunc func(ctx context.Context) ([]provider.ModelInfo, error)

// CLIFacts are detected facts about the installed CLI that apply to every
// model it runs.
type CLIFacts struct {
	// StreamJSON: the CLI streams machine-readable events.
	StreamJSON bool
}

// DiscoverOptions configure one discovery.
type DiscoverOptions struct {
	Provider string
	// Source names the discovery command ("agy models").
	Source string
	TTL    time.Duration
	Force  bool
	// TierOf assigns a routing tier and its source; nil leaves tiers empty.
	TierOf func(id, name string) (tier, source string)
	CLI    CLIFacts
}

// Discover returns the snapshot of key, running list when the cache is
// missing, stale, failed or force is set. On failure the previous list is
// returned, marked stale, with Error and ErrorKind set; no model is
// invented and nothing is substituted.
func (r *Registry) Discover(ctx context.Context, key string, list ListFunc, o DiscoverOptions) (*Snapshot, error) {
	if s := r.Snapshot(key, o.TTL); s != nil && !s.Stale && !o.Force && s.Error == "" {
		return s, nil
	}
	if list == nil {
		return nil, fmt.Errorf("%w: no model discovery for %s", provider.ErrUnsupported, key)
	}
	infos, err := list(ctx)
	r.mu.Lock()
	defer r.mu.Unlock()
	now := r.now().UTC()
	if err != nil {
		prev := r.doc.Snapshots[key]
		kind := errorKind(ctx, err)
		if prev == nil {
			return &Snapshot{Key: key, Provider: o.Provider, Source: o.Source, CheckedAt: now, Error: err.Error(), ErrorKind: kind}, err
		}
		cp := prev.clone()
		cp.Error, cp.ErrorKind, cp.Stale = err.Error(), kind, true
		return cp, err
	}
	release, canSave := r.beginWrite()
	defer release()
	prev := r.doc.Snapshots[key]
	s := &Snapshot{Key: key, Provider: o.Provider, Source: o.Source, CheckedAt: now}
	seen := map[string]bool{}
	for _, in := range infos {
		id := strings.TrimSpace(in.ID)
		if id == "" || seen[strings.ToLower(id)] {
			continue // duplicate entries in CLI output: first one wins
		}
		seen[strings.ToLower(id)] = true
		m := fromInfo(in, o, now)
		m.ID = id
		if obs := r.doc.Observations[key][strings.ToLower(id)]; obs != nil {
			cp := *obs
			m.Observed = &cp
		}
		s.Models = append(s.Models, m)
	}
	if prev != nil {
		old := map[string]bool{}
		for _, m := range prev.Models {
			old[strings.ToLower(m.ID)] = true
		}
		for _, m := range s.Models {
			if !old[strings.ToLower(m.ID)] {
				s.Added = append(s.Added, m.ID)
			}
		}
		for _, m := range prev.Models {
			if !seen[strings.ToLower(m.ID)] {
				s.Removed = append(s.Removed, m.ID)
			}
		}
		sort.Strings(s.Removed)
	}
	r.doc.Snapshots[key] = s
	if canSave {
		r.save()
	}
	return s.clone(), nil
}

func errorKind(ctx context.Context, err error) string {
	switch {
	case ctx.Err() != nil || errors.Is(err, context.Canceled) || errors.Is(err, context.DeadlineExceeded):
		return ErrKindCanceled
	case errors.Is(err, provider.ErrUnsupported):
		return ErrKindUnsupported
	case errors.Is(err, provider.ErrAuth):
		return ErrKindAuth
	case strings.Contains(strings.ToLower(err.Error()), "unrecognized"):
		return ErrKindFormat
	}
	return ErrKindExecution
}

// fromInfo builds a capability record from what the CLI reported.
func fromInfo(in provider.ModelInfo, o DiscoverOptions, now time.Time) Model {
	m := Model{
		ID: in.ID, Provider: o.Provider, DisplayName: in.DisplayName, Family: in.Family,
		ContextWindow: in.ContextWindow, MaxOutputTokens: in.MaxOutputTokens,
		Coding: FromBool(in.Coding), ToolCalling: FromBool(in.ToolCalling), Vision: FromBool(in.Vision),
		DefaultEffort: in.DefaultEffort, Default: in.Default,
		Availability: AvailListed, Source: o.Source, LastUpdated: now, Sources: map[string]string{},
	}
	if o.TierOf != nil {
		m.Tier, m.TierSource = o.TierOf(in.ID, in.DisplayName)
	}
	for _, e := range in.Efforts {
		if knownEffort(e) {
			m.SupportedEfforts = append(m.SupportedEfforts, strings.ToLower(e))
		}
	}
	if len(m.SupportedEfforts) > 0 {
		m.EffortSource = "model"
	}
	switch {
	case in.Reasoning != nil:
		m.Reasoning = FromBool(in.Reasoning)
		m.Sources[string(CapReasoning)] = o.Source
	case len(m.SupportedEfforts) > 0:
		// The CLI accepts reasoning-effort levels for this model.
		m.Reasoning = Supported
		m.Sources[string(CapReasoning)] = o.Source + " (effort levels)"
	}
	for c, v := range map[Capability]*bool{CapCoding: in.Coding, CapToolCalling: in.ToolCalling, CapVision: in.Vision} {
		if v != nil {
			m.Sources[string(c)] = o.Source
		}
	}
	if o.CLI.StreamJSON {
		m.Streaming = Supported
		m.Sources[string(CapStreaming)] = "CLI help (--output-format stream-json)"
	}
	if in.ContextWindow != nil {
		m.Sources["context_window"] = o.Source
	}
	if in.MaxOutputTokens != nil {
		m.Sources["max_output_tokens"] = o.Source
	}
	if len(m.Sources) == 0 {
		m.Sources = nil
	}
	m.normalize()
	return m
}

func knownEffort(s string) bool {
	for _, k := range provider.KnownEffortLevels {
		if strings.EqualFold(s, k) {
			return true
		}
	}
	return false
}

// Register adds one model record to the snapshot of key (creating it). It
// is used for adapter declarations and tests; discovery uses Discover. A
// model already present (case-insensitive) is rejected with
// ErrDuplicateModel; use Update to change it.
func (r *Registry) Register(key string, m Model) error {
	if strings.TrimSpace(m.ID) == "" || strings.TrimSpace(m.Provider) == "" || key == "" {
		return fmt.Errorf("%w: model id, provider and identity key are required", ErrInvalidModel)
	}
	for _, e := range m.SupportedEfforts {
		if !knownEffort(e) {
			return fmt.Errorf("%w: unknown effort level %q", ErrInvalidModel, e)
		}
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	release, canSave := r.beginWrite()
	defer release()
	s := r.doc.Snapshots[key]
	if s == nil {
		s = &Snapshot{Key: key, Provider: m.Provider, Source: m.Source, CheckedAt: r.now().UTC()}
		r.doc.Snapshots[key] = s
	} else if s.Find(m.ID) != nil {
		return fmt.Errorf("%w: %s in %s", ErrDuplicateModel, m.ID, key)
	}
	if m.LastUpdated.IsZero() {
		m.LastUpdated = r.now().UTC()
	}
	m.normalize()
	s.Models = append(s.Models, m.clone())
	if canSave {
		r.save()
	}
	return nil
}

// Update changes one registered model in place.
func (r *Registry) Update(key, id string, fn func(*Model)) error {
	r.mu.Lock()
	defer r.mu.Unlock()
	release, canSave := r.beginWrite()
	defer release()
	m := r.doc.Snapshots[key].Find(id)
	if m == nil {
		return fmt.Errorf("%w: %s in %s", ErrUnknownModel, id, key)
	}
	fn(m)
	m.LastUpdated = r.now().UTC()
	m.normalize()
	if canSave {
		r.save()
	}
	return nil
}

// Find returns a copy of model id of key.
func (r *Registry) Find(key, id string) (Model, bool) {
	r.mu.RLock()
	defer r.mu.RUnlock()
	if m := r.doc.Snapshots[key].Find(id); m != nil {
		return m.clone(), true
	}
	return Model{}, false
}

// AvailabilityOf reports how model id of key is known to be available.
func (r *Registry) AvailabilityOf(key, id string) Availability {
	r.mu.RLock()
	defer r.mu.RUnlock()
	s := r.doc.Snapshots[key]
	if m := s.Find(id); m != nil {
		return m.Availability
	}
	if s.WasRemoved(id) {
		return AvailRemoved
	}
	if o := r.doc.Observations[key][strings.ToLower(id)]; o != nil && o.Successes > 0 {
		return AvailObserved
	}
	return AvailUnknown
}

// Query selects models across identities.
type Query struct {
	// Provider / Key restrict the identities ("" = all).
	Provider string
	Key      string
	// Capability with Status selects models whose capability has that state
	// (Status "" means Supported).
	Capability Capability
	Status     Status
	// Effort selects models that report support for this effort level.
	Effort string
	// VerifiedOnly keeps models listed or observed for the account.
	VerifiedOnly bool
}

// Query returns copies of the models matching q, ordered by identity and
// listing order.
func (r *Registry) Query(q Query) []Model {
	r.mu.RLock()
	defer r.mu.RUnlock()
	keys := make([]string, 0, len(r.doc.Snapshots))
	for k := range r.doc.Snapshots {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	want := q.Status
	if want == "" {
		want = Supported
	}
	var out []Model
	for _, k := range keys {
		s := r.doc.Snapshots[k]
		if (q.Key != "" && k != q.Key) || (q.Provider != "" && s.Provider != q.Provider) {
			continue
		}
		for _, m := range s.Models {
			if q.VerifiedOnly && !m.Verified {
				continue
			}
			if q.Capability != "" && m.Capability(q.Capability) != want {
				continue
			}
			if q.Effort != "" && !contains(m.SupportedEfforts, q.Effort) {
				continue
			}
			out = append(out, m.clone())
		}
	}
	return out
}

// Observe records the outcome of a local run of model under key. Only an
// explicit model value is recorded (never the CLI's unnamed default).
func (r *Registry) Observe(key, providerName, model string, success bool) {
	model = strings.TrimSpace(model)
	if key == "" || model == "" {
		return
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	release, canSave := r.beginWrite()
	defer release()
	byModel := r.doc.Observations[key]
	if byModel == nil {
		byModel = map[string]*Observation{}
		r.doc.Observations[key] = byModel
	}
	id := strings.ToLower(model)
	o := byModel[id]
	if o == nil {
		if len(byModel) >= maxObservedPerKey {
			evictOldest(byModel)
		}
		o = &Observation{}
		byModel[id] = o
	}
	now := r.now().UTC()
	if success {
		o.Successes++
		o.LastSuccess = now
	} else {
		o.Failures++
		o.LastFailure = now
	}
	if m := r.doc.Snapshots[key].Find(model); m != nil {
		cp := *o
		m.Observed = &cp
	}
	if canSave {
		r.save()
	}
}

func evictOldest(byModel map[string]*Observation) {
	oldest, at := "", time.Time{}
	for id, o := range byModel {
		t := o.LastSuccess
		if o.LastFailure.After(t) {
			t = o.LastFailure
		}
		if oldest == "" || t.Before(at) {
			oldest, at = id, t
		}
	}
	delete(byModel, oldest)
}

// ObservedModels returns, for an identity whose CLI cannot list models,
// records of the models that completed a local run successfully. They are
// verified for the account but not an exhaustive list.
func (r *Registry) ObservedModels(key, providerName string) []Model {
	r.mu.RLock()
	defer r.mu.RUnlock()
	byModel := r.doc.Observations[key]
	ids := make([]string, 0, len(byModel))
	for id, o := range byModel {
		if o.Successes > 0 {
			ids = append(ids, id)
		}
	}
	sort.Strings(ids)
	out := make([]Model, 0, len(ids))
	for _, id := range ids {
		o := *byModel[id]
		m := Model{ID: id, Provider: providerName, Availability: AvailObserved, Source: "observed run", LastUpdated: o.LastSuccess, Observed: &o}
		m.normalize()
		out = append(out, m)
	}
	return out
}

// EffortCheck is the verdict on an effort level for a model.
type EffortCheck struct {
	Effort string `json:"effort"`
	Status Status `json:"status"`
	// Levels are the supported levels the verdict was based on.
	Levels []string `json:"levels,omitempty"`
	// Source is "model" (reported for the model), "cli" (documented for
	// --effort) or "" (unknown).
	Source string `json:"source,omitempty"`
	Reason string `json:"reason"`
}

// ValidateEffort checks an effort level against what the model and the CLI
// report. It never guesses: without per-model levels on a CLI whose levels
// differ per model, the verdict is unknown.
func ValidateEffort(m *Model, sel provider.ModelSelection, effort string) EffortCheck {
	effort = strings.ToLower(strings.TrimSpace(effort))
	c := EffortCheck{Effort: effort, Status: Unknown}
	switch {
	case !knownEffort(effort):
		c.Status, c.Reason = Unsupported, fmt.Sprintf("%q is not a recognized effort level (%s)", effort, strings.Join(provider.KnownEffortLevels, ", "))
	case !sel.EffortFlag:
		c.Status, c.Reason = Unsupported, "the installed CLI does not document --effort"
	case m != nil && len(m.SupportedEfforts) > 0:
		c.Levels, c.Source = m.SupportedEfforts, "model"
		if contains(m.SupportedEfforts, effort) {
			c.Status, c.Reason = Supported, "reported for this model"
		} else {
			c.Status, c.Reason = Unsupported, "not among the levels reported for this model"
		}
	case sel.EffortPerModel:
		c.Reason = "levels differ per model and are not reported for this model"
	case len(sel.EffortLevels) > 0:
		c.Levels, c.Source = sel.EffortLevels, "cli"
		if contains(sel.EffortLevels, effort) {
			c.Status, c.Reason = Supported, "documented for --effort by the CLI"
		} else {
			c.Status, c.Reason = Unsupported, "not among the levels the CLI documents for --effort"
		}
	default:
		c.Reason = "the CLI accepts --effort but does not list its levels"
	}
	return c
}

// ValidateEffort checks an effort for model id of key.
func (r *Registry) ValidateEffort(key, id string, sel provider.ModelSelection, effort string) EffortCheck {
	m, ok := r.Find(key, id)
	if !ok {
		return ValidateEffort(nil, sel, effort)
	}
	return ValidateEffort(&m, sel, effort)
}

func contains(list []string, s string) bool {
	for _, x := range list {
		if strings.EqualFold(x, s) {
			return true
		}
	}
	return false
}
