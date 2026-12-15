package account

import (
	"errors"
	"fmt"
)

// QuotaState is what verified quota data says about an account.
type QuotaState int

// Quota states used by automatic selection.
const (
	QuotaUnknown   QuotaState = iota // no verified data: never treated as available or exhausted
	QuotaAvailable                   // verified data shows remaining quota
	QuotaExhausted                   // verified data shows the limit reached
)

// SelectInput describes how an account is chosen for a new conversation.
// Resumed conversations never come here: they keep the account recorded in
// their session.
type SelectInput struct {
	Provider string
	// Explicit is an account ID from --account or /account use.
	Explicit string
	// Interactive is the REPL's current selection for this provider.
	Interactive string
	// ConfigDefault is accounts.default_<provider> from the user config.
	ConfigDefault string
	// Auto enables accounts.auto_selection: when the preferred account is
	// not eligible (disabled, verified as signed out, or verified as out of
	// quota), the next eligible account is used instead.
	Auto bool
	// Quota reports verified quota state for an account (nil = unknown).
	Quota func(accountID string) QuotaState
}

// Selection is the chosen account (nil = the provider's native login with
// no registered account) and why.
type Selection struct {
	Account *Account
	Reason  string
}

// ErrNoEligible is returned when every registered account is unusable.
var ErrNoEligible = errors.New("no eligible account")

// Select picks the account for a new conversation of in.Provider.
func (r *Registry) Select(in SelectInput) (Selection, error) {
	if r == nil {
		if in.Explicit != "" {
			return Selection{}, fmt.Errorf("%w: %s (no accounts are registered)", ErrNotFound, in.Explicit)
		}
		return Selection{Reason: "native login (no accounts registered)"}, nil
	}
	accounts := r.ForProvider(in.Provider)
	if in.Explicit != "" {
		a, err := r.Get(in.Explicit)
		if err != nil {
			return Selection{}, err
		}
		if a.Provider != in.Provider {
			return Selection{}, fmt.Errorf("account %s belongs to %s, not %s", a.ID, a.Provider, in.Provider)
		}
		if err := usable(a); err != nil {
			return Selection{}, err
		}
		return Selection{Account: a, Reason: "selected explicitly"}, nil
	}
	if len(accounts) == 0 {
		return Selection{Reason: "native login (no " + DisplayProvider(in.Provider) + " accounts registered)"}, nil
	}
	type cand struct {
		id, reason string
	}
	var prefs []cand
	if in.Interactive != "" {
		prefs = append(prefs, cand{in.Interactive, "interactive selection"})
	}
	if id := r.ActiveID(in.Provider); id != "" {
		prefs = append(prefs, cand{id, "active account"})
	}
	if in.ConfigDefault != "" {
		prefs = append(prefs, cand{in.ConfigDefault, "accounts.default_" + in.Provider})
	}
	if id := r.DefaultID(in.Provider); id != "" {
		prefs = append(prefs, cand{id, "default account"})
	}
	var preferred *Account
	reason := ""
	for _, p := range prefs {
		if a, err := r.Get(p.id); err == nil && a.Provider == in.Provider && a.Enabled {
			preferred, reason = a, p.reason
			break
		}
	}
	if preferred == nil {
		for _, a := range accounts {
			if a.Enabled && a.Isolated() {
				preferred, reason = a, "first enabled account"
				break
			}
		}
	}
	if preferred == nil {
		return Selection{}, fmt.Errorf("%w for %s: every registered account is disabled or not isolated (enable one with `RO accounts enable <id>`)", ErrNoEligible, DisplayProvider(in.Provider))
	}
	if !in.Auto {
		if err := usable(preferred); err != nil {
			return Selection{}, err
		}
		return Selection{Account: preferred, Reason: reason}, nil
	}
	eligible := func(a *Account) bool {
		if usable(a) != nil || a.State().Blocking() {
			return false
		}
		return in.Quota == nil || in.Quota(a.ID) != QuotaExhausted
	}
	if eligible(preferred) {
		return Selection{Account: preferred, Reason: reason}, nil
	}
	for _, a := range accounts {
		if a.ID != preferred.ID && eligible(a) {
			return Selection{Account: a, Reason: fmt.Sprintf("automatic selection: %s is not eligible", preferred.ID)}, nil
		}
	}
	return Selection{}, fmt.Errorf("%w for %s: no account is enabled, signed in and within verified quota", ErrNoEligible, DisplayProvider(in.Provider))
}

func usable(a *Account) error {
	if !a.Enabled {
		return fmt.Errorf("account %s is disabled (enable it with `RO accounts enable %s`)", a.ID, a.ID)
	}
	if !a.Isolated() {
		return fmt.Errorf("account %s is NOT ISOLATED: the %s CLI has no supported way to sign it in independently, so it cannot be used", a.ID, DisplayProvider(a.Provider))
	}
	return nil
}
