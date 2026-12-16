package config

import (
	"reflect"
	"sort"
	"strings"
)

// projectSafeKeys is the allowlist of settings a repository-provided project
// config may set before the user has explicitly trusted it. Everything else
// (permissions, [computer], [security], quality commands and switches,
// provider paths and arguments, isolation, cross-review, storage and
// retention, persistent prompt history, and any field added later) is
// ignored until `rorch config trust`. An entry names a key or a whole table;
// "*" matches one segment (a provider name). Matching ignores case, like the
// TOML decoder does when it maps keys onto struct fields.
var projectSafeKeys = []string{
	"general.default_provider",
	"general.routing_mode",
	"general.auto_failover",
	"general.log_level",
	"general.color",
	"context",
	"optimization",
	"cache",
	"repl.max_history",
	"repl.show_chat_header",
	"repl.show_status_bar",
	"session.auto_reuse",
	"session.reuse_window",
	"session.max_sessions",
	"session.transfer_budget_tokens",
	"session.interrupted_after",
	"execution.timeout",
	"execution.review_timeout",
	"execution.kill_grace",
	"arena",
	"review.reviewer",
	"quality.max_fix_attempts",
	"analytics",
	"router",
	"providers.*.enabled",
	"providers.*.model",
	"providers.*.model_discovery",
	"providers.*.quota_aware_routing",
}

type keyAccess int

const (
	keyDenied  keyAccess = iota // not allowed, nor is anything below it
	keyPartial                  // only some keys below it are allowed
	keyAllowed                  // allowed, with everything below it
)

var projectSafePatterns = func() [][]string {
	out := make([][]string, len(projectSafeKeys))
	for i, k := range projectSafeKeys {
		out[i] = strings.Split(k, ".")
	}
	return out
}()

func segmentMatches(pattern, key string) bool {
	return pattern == "*" || strings.EqualFold(pattern, key)
}

// projectKeyAccess classifies a key path against projectSafeKeys.
func projectKeyAccess(path []string) keyAccess {
	access := keyDenied
	for _, pat := range projectSafePatterns {
		n := len(pat)
		if len(path) < n {
			n = len(path)
		}
		match := true
		for i := 0; i < n; i++ {
			if !segmentMatches(pat[i], path[i]) {
				match = false
				break
			}
		}
		if !match {
			continue
		}
		if len(pat) <= len(path) {
			return keyAllowed
		}
		access = keyPartial
	}
	return access
}

// ProjectKeyAllowedUntrusted reports whether a dotted key from a project
// config applies before the user has trusted that config.
func ProjectKeyAllowedUntrusted(dotted string) bool {
	return projectKeyAccess(strings.Split(dotted, ".")) == keyAllowed
}

// filterUntrusted removes from a decoded project config document every key
// that is not on the allowlist, returning the removed keys sorted.
func filterUntrusted(m map[string]any) []string {
	var removed []string
	filterUntrustedAt(m, nil, &removed)
	sort.Strings(removed)
	return removed
}

func filterUntrustedAt(m map[string]any, prefix []string, removed *[]string) {
	for k, v := range m {
		path := append(append([]string{}, prefix...), k)
		switch projectKeyAccess(path) {
		case keyAllowed:
			continue
		case keyPartial:
			if sub, ok := v.(map[string]any); ok {
				filterUntrustedAt(sub, path, removed)
				continue
			}
		}
		delete(m, k)
		*removed = append(*removed, strings.Join(path, "."))
	}
}

// cloneConfig returns a deep copy of c.
func cloneConfig(c *Config) *Config {
	return deepCopy(reflect.ValueOf(c)).Interface().(*Config)
}

func deepCopy(v reflect.Value) reflect.Value {
	switch v.Kind() {
	case reflect.Ptr:
		if v.IsNil() {
			return reflect.Zero(v.Type())
		}
		n := reflect.New(v.Type().Elem())
		n.Elem().Set(deepCopy(v.Elem()))
		return n
	case reflect.Struct:
		n := reflect.New(v.Type()).Elem()
		n.Set(v)
		for i := 0; i < v.NumField(); i++ {
			if n.Field(i).CanSet() {
				n.Field(i).Set(deepCopy(v.Field(i)))
			}
		}
		return n
	case reflect.Slice:
		if v.IsNil() {
			return reflect.Zero(v.Type())
		}
		n := reflect.MakeSlice(v.Type(), v.Len(), v.Len())
		for i := 0; i < v.Len(); i++ {
			n.Index(i).Set(deepCopy(v.Index(i)))
		}
		return n
	case reflect.Map:
		if v.IsNil() {
			return reflect.Zero(v.Type())
		}
		n := reflect.MakeMapWithSize(v.Type(), v.Len())
		it := v.MapRange()
		for it.Next() {
			n.SetMapIndex(it.Key(), deepCopy(it.Value()))
		}
		return n
	}
	return v
}

// tomlName returns the TOML key of a struct field ("" when it has none).
func tomlName(f reflect.StructField) string {
	if f.PkgPath != "" {
		return ""
	}
	name, _, _ := strings.Cut(f.Tag.Get("toml"), ",")
	if name == "-" {
		return ""
	}
	if name == "" {
		name = f.Name
	}
	return name
}

// restoreUntrusted resets every setting of cur that is not on the allowlist
// to its value in before, and reports whether anything had changed. It backs
// up filterUntrusted: however a key reached the decoder, an untrusted
// project config can only change allowlisted settings.
func restoreUntrusted(cur, before *Config) bool {
	return restoreAt(reflect.ValueOf(cur).Elem(), reflect.ValueOf(before).Elem(), nil)
}

func restoreAt(cur, before reflect.Value, path []string) bool {
	access := keyPartial // the root
	if len(path) > 0 {
		access = projectKeyAccess(path)
	}
	switch access {
	case keyAllowed:
		return false
	case keyPartial:
		switch cur.Kind() {
		case reflect.Struct:
			changed := false
			for i := 0; i < cur.NumField(); i++ {
				name := tomlName(cur.Type().Field(i))
				if name == "" || !cur.Field(i).CanSet() {
					continue
				}
				if restoreAt(cur.Field(i), before.Field(i), append(append([]string{}, path...), name)) {
					changed = true
				}
			}
			return changed
		case reflect.Ptr:
			if !cur.IsNil() && !before.IsNil() {
				return restoreAt(cur.Elem(), before.Elem(), path)
			}
			if !cur.IsNil() { // added by the project config
				zero := reflect.New(cur.Type().Elem())
				return restoreAt(cur.Elem(), zero.Elem(), path)
			}
		case reflect.Map:
			if cur.IsNil() || cur.Type().Elem().Kind() != reflect.Ptr {
				break
			}
			changed := false
			for _, k := range cur.MapKeys() {
				bv := reflect.Value{}
				if !before.IsNil() {
					bv = before.MapIndex(k)
				}
				if !bv.IsValid() {
					bv = reflect.Zero(cur.Type().Elem())
				}
				cv := cur.MapIndex(k)
				if cv.IsNil() {
					// Map values are not settable in place: replace them.
					if !reflect.DeepEqual(cv.Interface(), bv.Interface()) {
						cur.SetMapIndex(k, deepCopy(bv))
						changed = true
					}
					continue
				}
				if restoreAt(cv, bv, append(append([]string{}, path...), k.String())) {
					changed = true
				}
			}
			if !before.IsNil() {
				for _, k := range before.MapKeys() {
					if !cur.MapIndex(k).IsValid() {
						cur.SetMapIndex(k, deepCopy(before.MapIndex(k)))
						changed = true
					}
				}
			}
			return changed
		}
	}
	if reflect.DeepEqual(cur.Interface(), before.Interface()) {
		return false
	}
	cur.Set(deepCopy(before))
	return true
}
