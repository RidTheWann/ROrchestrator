package account

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"sync"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/config"
	"github.com/RidTheWann/ROrchestrator/internal/fsutil"
)

const (
	schemaName    = "rorch.accounts"
	schemaVersion = 1
)

// Errors returned by the registry.
var (
	ErrNotFound  = errors.New("account not found")
	ErrDuplicate = errors.New("account already exists")
	// ErrSingleProfile: the provider's official CLI supports one native
	// account only (Antigravity), so no further profile is created.
	ErrSingleProfile = errors.New("multiple accounts are not supported for this provider")
)

type document struct {
	Accounts []*Account `json:"accounts"`
	// Defaults maps provider -> default account ID.
	Defaults map[string]string `json:"defaults,omitempty"`
	// Active maps provider -> account selected with `RO accounts use`.
	// It takes precedence over Defaults for new conversations.
	Active map[string]string `json:"active,omitempty"`
}

// Registry is the user-level account registry. It is safe for concurrent
// use within one process; writes are atomic on disk.
type Registry struct {
	mu   sync.Mutex
	dir  string // <user config>/accounts
	doc  document
	path string
	// readOnly is set when the stored file is newer than this binary, so it
	// is never overwritten with an older schema.
	readOnly bool
}

// DefaultDir returns <user config dir>/accounts.
func DefaultDir() (string, error) {
	d, err := config.UserConfigDir()
	if err != nil {
		return "", err
	}
	return filepath.Join(d, "accounts"), nil
}

// OpenDefault opens the registry in DefaultDir.
func OpenDefault() (*Registry, []string, error) {
	d, err := DefaultDir()
	if err != nil {
		return nil, nil, err
	}
	return Open(d)
}

// Cross-process lock on registry.json: every change re-reads the stored
// registry and saves it while holding the lock, so parallel ROrchestrator
// processes never overwrite each other's changes.
const (
	registryLockWait  = 15 * time.Second
	registryLockStale = 2 * time.Minute
)

// Open loads the registry stored in dir. A missing registry is empty. A
// corrupt registry is moved aside (registry.json.corrupt-<time>) and an
// empty one is used; the returned warnings say so. A registry written by a
// newer ROrchestrator is loaded read-only.
func Open(dir string) (*Registry, []string, error) {
	r := &Registry{dir: dir, path: filepath.Join(dir, "registry.json")}
	r.doc.Defaults, r.doc.Active = map[string]string{}, map[string]string{}
	if err := checkNoSymlink(r.path); err != nil {
		return nil, nil, err
	}
	doc, readOnly, warnings, err := loadDocument(r.path)
	if err != nil {
		return nil, nil, err
	}
	if doc != nil {
		r.doc = *doc
	}
	r.readOnly = readOnly
	return r, warnings, nil
}

// loadDocument reads and sanitizes the registry at path. doc is nil when the
// file is missing or was corrupt (and has been moved aside).
func loadDocument(path string) (doc *document, readOnly bool, warnings []string, err error) {
	var d document
	_, rerr := fsutil.ReadVersionedJSON(path, schemaName, schemaVersion, &d)
	switch {
	case rerr == nil:
	case errors.Is(rerr, os.ErrNotExist):
		d = document{}
	case errors.Is(rerr, fsutil.ErrSchemaMismatch) && newerSchema(path):
		readOnly = true
		warnings = append(warnings, fmt.Sprintf("%s was written by a newer ROrchestrator; accounts are read-only until you upgrade", path))
		d = document{}
		_ = json.Unmarshal(dataOf(path), &d)
	default:
		aside := path + ".corrupt-" + time.Now().UTC().Format("20060102T150405Z")
		if mvErr := os.Rename(path, aside); mvErr != nil {
			return nil, false, nil, fmt.Errorf("account registry %s is unreadable (%v) and could not be moved aside: %w", path, rerr, mvErr)
		}
		warnings = append(warnings, fmt.Sprintf("account registry was unreadable (%v); moved to %s and started empty", rerr, aside))
		return nil, false, warnings, nil
	}
	warnings = append(warnings, sanitize(&d)...)
	return &d, readOnly, warnings, nil
}

// sanitize drops entries that cannot be valid (hand-edited files), including
// any configuration the provider's official CLI cannot support (a second
// Antigravity account, or one that is not its native login).
func sanitize(d *document) []string {
	var warnings []string
	if d.Defaults == nil {
		d.Defaults = map[string]string{}
	}
	if d.Active == nil {
		d.Active = map[string]string{}
	}
	kept := d.Accounts[:0]
	single := map[string]bool{}
	for _, a := range d.Accounts {
		if a == nil || ValidateID(a.ID) != nil || !ValidProvider(a.Provider) {
			if a != nil {
				warnings = append(warnings, fmt.Sprintf("ignored invalid account entry %q", a.ID))
			}
			continue
		}
		if a.Isolation == "" {
			a.Isolation = defaultIsolationFor(a.Provider, false)
		}
		if a.Isolation != IsolationNative && a.Isolation != IsolationConfigDir {
			warnings = append(warnings, fmt.Sprintf("ignored account entry %q: unsupported isolation %q", a.ID, a.Isolation))
			continue
		}
		if !StaticCapabilities(a.Provider).SupportsMultipleAccounts {
			if single[a.Provider] || a.ID != AntigravityProfileID || a.Isolation != IsolationNative {
				warnings = append(warnings, fmt.Sprintf("ignored account entry %q: %s supports only its native %q profile", a.ID, DisplayProvider(a.Provider), AntigravityProfileID))
				continue
			}
			single[a.Provider] = true
		}
		kept = append(kept, a)
	}
	d.Accounts = kept
	return warnings
}

// beginWrite starts a change (caller holds mu): it takes the cross-process
// lock and reloads the stored registry, so the change applies to what other
// processes saved since Open. The returned function releases the lock; the
// caller must save before calling it.
func (r *Registry) beginWrite() (func(), error) {
	if r.readOnly {
		return nil, fmt.Errorf("account registry %s was written by a newer ROrchestrator; refusing to overwrite it", r.path)
	}
	if err := ensurePrivateDir(r.dir); err != nil {
		return nil, err
	}
	if err := checkNoSymlink(r.path); err != nil {
		return nil, err
	}
	unlock, err := fsutil.Lock(context.Background(), r.path+".lock", registryLockWait, registryLockStale)
	if err != nil {
		return nil, fmt.Errorf("account registry is busy (another ROrchestrator process is changing it): %w", err)
	}
	doc, readOnly, _, err := loadDocument(r.path)
	if err != nil {
		unlock()
		return nil, err
	}
	if readOnly {
		r.readOnly = true
		unlock()
		return nil, fmt.Errorf("account registry %s was written by a newer ROrchestrator; refusing to overwrite it", r.path)
	}
	// A corrupt file was moved aside: keep the last state this process
	// knew, which the caller's save writes back.
	if doc != nil {
		r.doc = *doc
	}
	return unlock, nil
}

func newerSchema(path string) bool {
	b, err := os.ReadFile(path)
	if err != nil {
		return false
	}
	var env fsutil.Envelope
	return json.Unmarshal(b, &env) == nil && env.Schema == schemaName && env.Version > schemaVersion
}

func dataOf(path string) []byte {
	b, _ := os.ReadFile(path)
	var env fsutil.Envelope
	if json.Unmarshal(b, &env) != nil {
		return nil
	}
	return env.Data
}

// Dir returns the registry directory.
func (r *Registry) Dir() string { return r.dir }

// Path returns the registry file path.
func (r *Registry) Path() string { return r.path }

// save persists the registry (caller holds mu).
func (r *Registry) save() error {
	if r.readOnly {
		return fmt.Errorf("account registry %s was written by a newer ROrchestrator; refusing to overwrite it", r.path)
	}
	if err := ensurePrivateDir(r.dir); err != nil {
		return err
	}
	if err := checkNoSymlink(r.path); err != nil {
		return err
	}
	return fsutil.WriteVersionedJSON(r.path, schemaName, schemaVersion, r.doc)
}

// List returns copies of all accounts in registration order.
func (r *Registry) List() []*Account {
	r.mu.Lock()
	defer r.mu.Unlock()
	out := make([]*Account, 0, len(r.doc.Accounts))
	for _, a := range r.doc.Accounts {
		cp := *a
		out = append(out, &cp)
	}
	return out
}

// ForProvider returns copies of the accounts of one provider.
func (r *Registry) ForProvider(name string) []*Account {
	var out []*Account
	for _, a := range r.List() {
		if a.Provider == name {
			out = append(out, a)
		}
	}
	return out
}

// Len returns the number of registered accounts.
func (r *Registry) Len() int {
	r.mu.Lock()
	defer r.mu.Unlock()
	return len(r.doc.Accounts)
}

// Get returns a copy of an account.
func (r *Registry) Get(id string) (*Account, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	a := r.find(id)
	if a == nil {
		return nil, fmt.Errorf("%w: %s", ErrNotFound, id)
	}
	cp := *a
	return &cp, nil
}

func (r *Registry) find(id string) *Account {
	for _, a := range r.doc.Accounts {
		if a.ID == id {
			return a
		}
	}
	return nil
}

func (r *Registry) nativeFor(providerName string) *Account {
	for _, a := range r.doc.Accounts {
		if a.Provider == providerName && a.Isolation == IsolationNative {
			return a
		}
	}
	return nil
}

func defaultIsolationFor(providerName string, native bool) string {
	if providerName == ProviderClaude && !native {
		return IsolationConfigDir
	}
	return IsolationNative
}

// AddOptions configure a new account.
type AddOptions struct {
	Provider  string
	ID        string
	Name      string
	PlanLabel string
	Model     string
	// Native registers the provider's existing global login instead of an
	// isolated profile (Claude only; the single Antigravity profile is
	// always the native login).
	Native bool
}

// Add registers an account. The first account of a provider becomes its
// default. For config-dir accounts the private profile directory is
// created (empty: the native CLI fills it during sign-in).
func (r *Registry) Add(o AddOptions) (*Account, error) {
	o.Provider = strings.ToLower(strings.TrimSpace(o.Provider))
	if !ValidProvider(o.Provider) {
		return nil, fmt.Errorf("unknown provider %q (use claude or antigravity)", o.Provider)
	}
	caps := StaticCapabilities(o.Provider)
	if !caps.SupportsMultipleAccounts {
		// Single native profile providers (Antigravity): one fixed ID.
		if o.ID == "" {
			o.ID = AntigravityProfileID
		}
		if o.ID != AntigravityProfileID {
			return nil, fmt.Errorf("%w: %s has a single native profile named %q; multiple accounts are not supported by its official CLI", ErrSingleProfile, DisplayProvider(o.Provider), AntigravityProfileID)
		}
	}
	if err := ValidateID(o.ID); err != nil {
		return nil, err
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	unlock, err := r.beginWrite()
	if err != nil {
		return nil, err
	}
	defer unlock()
	if !caps.SupportsMultipleAccounts {
		for _, x := range r.doc.Accounts {
			if x.Provider == o.Provider {
				return nil, fmt.Errorf("%w: the %s profile %q is already registered; its official CLI supports one native account", ErrSingleProfile, DisplayProvider(o.Provider), x.ID)
			}
		}
	}
	if r.find(o.ID) != nil {
		return nil, fmt.Errorf("%w: %s", ErrDuplicate, o.ID)
	}
	if existingNative := r.nativeFor(o.Provider); o.Native && existingNative != nil {
		return nil, fmt.Errorf("%s already represents the native %s login; only one account can", existingNative.ID, DisplayProvider(o.Provider))
	}
	now := time.Now().UTC()
	a := &Account{ID: o.ID, Provider: o.Provider, Name: strings.TrimSpace(o.Name), PlanLabel: strings.TrimSpace(o.PlanLabel),
		Enabled: true, Model: strings.TrimSpace(o.Model), CreatedAt: now, UpdatedAt: now,
		Isolation: defaultIsolationFor(o.Provider, o.Native)}
	if a.Name == "" {
		a.Name = a.ID
	}
	if a.Isolation == IsolationConfigDir {
		if _, err := r.ensureProfileDir(a); err != nil {
			return nil, err
		}
	}
	r.doc.Accounts = append(r.doc.Accounts, a)
	if r.doc.Defaults[a.Provider] == "" {
		r.doc.Defaults[a.Provider] = a.ID
	}
	if err := r.save(); err != nil {
		r.doc.Accounts = r.doc.Accounts[:len(r.doc.Accounts)-1]
		return nil, err
	}
	cp := *a
	return &cp, nil
}

// Update applies fn to an account and persists it.
func (r *Registry) Update(id string, fn func(a *Account) error) (*Account, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	unlock, err := r.beginWrite()
	if err != nil {
		return nil, err
	}
	defer unlock()
	a := r.find(id)
	if a == nil {
		return nil, fmt.Errorf("%w: %s", ErrNotFound, id)
	}
	before := *a
	if err := fn(a); err != nil {
		*a = before
		return nil, err
	}
	a.ID, a.Provider, a.Isolation, a.CreatedAt = before.ID, before.Provider, before.Isolation, before.CreatedAt
	a.UpdatedAt = time.Now().UTC()
	if err := r.save(); err != nil {
		*a = before
		return nil, err
	}
	cp := *a
	return &cp, nil
}

// Rename changes an account's display name. IDs are stable because
// sessions and analytics refer to them.
func (r *Registry) Rename(id, name string) (*Account, error) {
	name = strings.TrimSpace(name)
	if name == "" {
		return nil, errors.New("name must not be empty")
	}
	return r.Update(id, func(a *Account) error { a.Name = name; return nil })
}

// SetPlan changes the informational plan label.
func (r *Registry) SetPlan(id, plan string) (*Account, error) {
	return r.Update(id, func(a *Account) error { a.PlanLabel = strings.TrimSpace(plan); return nil })
}

// SetModel changes the preferred model ("" restores the CLI default).
func (r *Registry) SetModel(id, model string) (*Account, error) {
	return r.Update(id, func(a *Account) error { a.Model = strings.TrimSpace(model); return nil })
}

// SetEnabled enables or disables an account.
func (r *Registry) SetEnabled(id string, enabled bool) (*Account, error) {
	return r.Update(id, func(a *Account) error { a.Enabled = enabled; return nil })
}

// RecordStatus stores the result of a verified status check.
func (r *Registry) RecordStatus(id string, st Status) error {
	_, err := r.Update(id, func(a *Account) error { s := st; a.LastStatus = &s; return nil })
	return err
}

// SetDefault makes id the default account of its provider.
func (r *Registry) SetDefault(id string) (*Account, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	unlock, err := r.beginWrite()
	if err != nil {
		return nil, err
	}
	defer unlock()
	a := r.find(id)
	if a == nil {
		return nil, fmt.Errorf("%w: %s", ErrNotFound, id)
	}
	prev := r.doc.Defaults[a.Provider]
	r.doc.Defaults[a.Provider] = a.ID
	if err := r.save(); err != nil {
		r.doc.Defaults[a.Provider] = prev
		return nil, err
	}
	cp := *a
	return &cp, nil
}

// Use selects id as the active account of its provider for new
// conversations. Existing conversations keep their own account.
func (r *Registry) Use(id string) (*Account, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	unlock, err := r.beginWrite()
	if err != nil {
		return nil, err
	}
	defer unlock()
	a := r.find(id)
	if a == nil {
		return nil, fmt.Errorf("%w: %s", ErrNotFound, id)
	}
	if !a.Enabled {
		return nil, fmt.Errorf("account %s is disabled; enable it first", id)
	}
	prev := r.doc.Active[a.Provider]
	r.doc.Active[a.Provider] = a.ID
	if err := r.save(); err != nil {
		r.doc.Active[a.Provider] = prev
		return nil, err
	}
	cp := *a
	return &cp, nil
}

// DefaultID returns the default account ID of a provider ("" if none).
func (r *Registry) DefaultID(providerName string) string {
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.doc.Defaults[providerName]
}

// ActiveID returns the account selected with Use ("" if none).
func (r *Registry) ActiveID(providerName string) string {
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.doc.Active[providerName]
}

// RemoveResult describes what Remove did.
type RemoveResult struct {
	Account *Account `json:"account"`
	// ProfileDir is the account's profile directory ("" when it has none).
	ProfileDir string `json:"profile_dir,omitempty"`
	// ProfileDeleted is true only when the caller explicitly asked for the
	// profile directory (and the native login stored in it) to be deleted.
	ProfileDeleted bool `json:"profile_deleted"`
}

// Remove unregisters an account. With deleteProfile the account's private
// profile directory — which holds the native CLI's own login for that
// account — is deleted too; without it the directory is kept so the account
// can be registered again. Remove never runs a provider logout command and
// never touches the native global login.
func (r *Registry) Remove(id string, deleteProfile bool) (RemoveResult, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	unlock, err := r.beginWrite()
	if err != nil {
		return RemoveResult{}, err
	}
	defer unlock()
	idx := -1
	for i, a := range r.doc.Accounts {
		if a.ID == id {
			idx = i
		}
	}
	if idx < 0 {
		return RemoveResult{}, fmt.Errorf("%w: %s", ErrNotFound, id)
	}
	a := r.doc.Accounts[idx]
	res := RemoveResult{Account: a}
	if a.Isolation == IsolationConfigDir {
		res.ProfileDir = r.profileDir(a)
	}
	accounts := append(append([]*Account{}, r.doc.Accounts[:idx]...), r.doc.Accounts[idx+1:]...)
	prevAccounts, prevDef, prevAct := r.doc.Accounts, r.doc.Defaults[a.Provider], r.doc.Active[a.Provider]
	r.doc.Accounts = accounts
	if r.doc.Defaults[a.Provider] == a.ID {
		delete(r.doc.Defaults, a.Provider)
		for _, o := range accounts {
			if o.Provider == a.Provider && o.Enabled {
				r.doc.Defaults[a.Provider] = o.ID
				break
			}
		}
	}
	if r.doc.Active[a.Provider] == a.ID {
		delete(r.doc.Active, a.Provider)
	}
	if err := r.save(); err != nil {
		r.doc.Accounts, r.doc.Defaults[a.Provider], r.doc.Active[a.Provider] = prevAccounts, prevDef, prevAct
		return RemoveResult{}, err
	}
	if deleteProfile && res.ProfileDir != "" {
		if err := removeProfileDir(r.dir, res.ProfileDir); err != nil {
			return res, fmt.Errorf("account unregistered, but its profile directory was not deleted: %w", err)
		}
		res.ProfileDeleted = true
	}
	return res, nil
}

// ProfileDir returns the private directory of a config-dir account,
// creating it with owner-only permissions. It refuses symlinks anywhere
// below the registry directory.
func (r *Registry) ProfileDir(a *Account) (string, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.ensureProfileDir(a)
}

func (r *Registry) profileDir(a *Account) string {
	return filepath.Join(r.dir, a.Provider, a.ID)
}

func (r *Registry) ensureProfileDir(a *Account) (string, error) {
	if err := ValidateID(a.ID); err != nil {
		return "", err
	}
	if !ValidProvider(a.Provider) {
		return "", fmt.Errorf("unknown provider %q", a.Provider)
	}
	abs, err := filepath.Abs(r.profileDir(a))
	if err != nil {
		return "", err
	}
	for _, d := range []string{r.dir, filepath.Join(r.dir, a.Provider), abs} {
		if err := ensurePrivateDir(d); err != nil {
			return "", err
		}
	}
	return abs, nil
}

// ensurePrivateDir creates dir (0700, owner-only ACL on Windows) and fails
// if it exists as a symlink or non-directory.
func ensurePrivateDir(dir string) error {
	fi, err := os.Lstat(dir)
	switch {
	case err == nil:
		if fi.Mode()&os.ModeSymlink != 0 {
			return fmt.Errorf("refusing to use %s: it is a symbolic link", dir)
		}
		if !fi.IsDir() {
			return fmt.Errorf("refusing to use %s: not a directory", dir)
		}
	case errors.Is(err, os.ErrNotExist):
		if err := os.MkdirAll(dir, 0o700); err != nil {
			return err
		}
	default:
		return err
	}
	return restrictDir(dir)
}

func checkNoSymlink(path string) error {
	if fi, err := os.Lstat(path); err == nil && fi.Mode()&os.ModeSymlink != 0 {
		return fmt.Errorf("refusing to use %s: it is a symbolic link", path)
	}
	return nil
}

// removeProfileDir deletes a profile directory after checking that it is a
// real directory strictly inside the registry directory: neither it nor
// the provider directory between it and the registry may be a symbolic
// link (or a Windows junction), and the resolved path must still lie
// inside the resolved registry directory. The directory is first moved to
// a unique name directly below the registry directory and checked again,
// so a component swapped for a link after the checks cannot redirect the
// deletion.
func removeProfileDir(root, dir string) error {
	refuse := func(why string) error {
		return fmt.Errorf("refusing to delete %s: %s", dir, why)
	}
	rel, err := filepath.Rel(root, dir)
	if err != nil || rel == "." || strings.HasPrefix(rel, "..") || filepath.IsAbs(rel) {
		return refuse("not an account profile directory")
	}
	parts := strings.Split(filepath.ToSlash(rel), "/")
	if len(parts) != 2 || !ValidProvider(parts[0]) || ValidateID(parts[1]) != nil {
		return refuse("not an account profile directory")
	}
	providerDir := filepath.Join(root, parts[0])
	for i, p := range []string{providerDir, dir} {
		fi, err := os.Lstat(p)
		if errors.Is(err, os.ErrNotExist) {
			return nil
		}
		if err != nil {
			return err
		}
		if !isRealDir(fi) {
			if i == 0 {
				return refuse(providerDir + " is not a regular directory")
			}
			return refuse("not a regular directory")
		}
	}
	realRoot, err := filepath.EvalSymlinks(root)
	if err != nil {
		return err
	}
	realDir, err := filepath.EvalSymlinks(dir)
	if err != nil {
		return err
	}
	if r, err := filepath.Rel(realRoot, realDir); err != nil || filepath.ToSlash(r) != parts[0]+"/"+parts[1] {
		return refuse("it resolves outside the account registry")
	}
	trash := filepath.Join(root, fmt.Sprintf(".removing-%s-%s-%d", parts[0], parts[1], time.Now().UnixNano()))
	if err := os.Rename(dir, trash); err != nil {
		return err
	}
	fi, err := os.Lstat(trash)
	if err != nil {
		return err
	}
	if !isRealDir(fi) {
		// Put back whatever was swapped in; never follow it.
		_ = os.Rename(trash, dir)
		return refuse("it changed while being deleted")
	}
	return os.RemoveAll(trash)
}

// isRealDir reports whether fi (from Lstat) is a directory that is not a
// symbolic link or another kind of reparse point.
func isRealDir(fi os.FileInfo) bool {
	return fi.IsDir() && fi.Mode()&(os.ModeSymlink|os.ModeIrregular) == 0
}

// Summary counts accounts per provider.
func (r *Registry) Summary() map[string]int {
	out := map[string]int{}
	for _, a := range r.List() {
		out[a.Provider]++
	}
	return out
}

// Providers returns the providers with at least one account, sorted.
func (r *Registry) Providers() []string {
	var out []string
	for p := range r.Summary() {
		out = append(out, p)
	}
	sort.Strings(out)
	return out
}
