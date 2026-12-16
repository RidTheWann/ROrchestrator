// Package security implements ROrchestrator's defensive controls: secret
// redaction, secret-file exclusion, prompt-injection detection and fencing of
// untrusted text, and command policy checks.
package security

import (
	"regexp"
	"strings"
)

// Redacted is the placeholder that replaces detected secret material.
const Redacted = "[REDACTED]"

type redactRule struct {
	re *regexp.Regexp
	// keep is the number of leading submatch groups to keep verbatim. When
	// zero the whole match is replaced.
	keepGroup int
	// any lists literals of which every match of re contains at least one
	// (case-sensitive). anyFold is the same for case-insensitive rules,
	// compared against foldASCII of the text. They let a rule be skipped
	// without running the regular expression; they never change a result.
	any     []string
	anyFold []string
}

// mayMatch reports whether r.re can match s: false only when no required
// literal occurs. folded must be foldASCII(s) for rules with anyFold.
func (r redactRule) mayMatch(s string, folded func() string) bool {
	switch {
	case len(r.any) > 0:
		for _, lit := range r.any {
			if strings.Contains(s, lit) {
				return true
			}
		}
		return false
	case len(r.anyFold) > 0:
		f := folded()
		for _, lit := range r.anyFold {
			if strings.Contains(f, lit) {
				return true
			}
		}
		return false
	}
	return true
}

// foldASCII lower-cases s the way (?i) matching treats the ASCII letters:
// besides the ASCII upper-case letters, U+017F (long s) folds to 's' and
// U+212A (Kelvin sign) to 'k', and no other rune folds to an ASCII letter.
func foldASCII(s string) string {
	return strings.ReplaceAll(strings.ToLower(s), "\u017f", "s")
}

// secretKeyWords are literals one of which every secret-named key matched by
// the case-insensitive assignment rules contains.
var secretKeyWords = []string{"key", "secret", "token", "pass", "pwd"}

// Rules are ordered from most to least specific.
var redactRules = []redactRule{
	{re: regexp.MustCompile(`-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----[\s\S]*?(-----END [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----|$)`), any: []string{"-----BEGIN "}},
	{re: regexp.MustCompile(`\bsk-ant-[A-Za-z0-9_\-]{16,}`), any: []string{"sk-ant-"}},
	{re: regexp.MustCompile(`\bsk-(?:proj-)?[A-Za-z0-9_\-]{20,}`), any: []string{"sk-"}},
	// Stripe secret/restricted keys and webhook signing secrets.
	{re: regexp.MustCompile(`\b(?:[sr]k_(?:live|test)|whsec)_[A-Za-z0-9]{16,}`), any: []string{"k_live_", "k_test_", "whsec_"}},
	{re: regexp.MustCompile(`\bgh[pousr]_[A-Za-z0-9]{30,}`), any: []string{"ghp_", "gho_", "ghu_", "ghs_", "ghr_"}},
	{re: regexp.MustCompile(`\bgithub_pat_[A-Za-z0-9_]{40,}`), any: []string{"github_pat_"}},
	{re: regexp.MustCompile(`\bglpat-[A-Za-z0-9_\-]{20,}`), any: []string{"glpat-"}},
	{re: regexp.MustCompile(`\bxox[abposr]-[A-Za-z0-9\-]{10,}`), any: []string{"xoxa-", "xoxb-", "xoxp-", "xoxo-", "xoxs-", "xoxr-"}},
	{re: regexp.MustCompile(`\b(?:AKIA|ASIA)[0-9A-Z]{16}\b`), any: []string{"AKIA", "ASIA"}},
	{re: regexp.MustCompile(`\bAIza[0-9A-Za-z_\-]{35}\b`), any: []string{"AIza"}},
	{re: regexp.MustCompile(`\bya29\.[0-9A-Za-z_\-]{20,}`), any: []string{"ya29."}},
	{re: regexp.MustCompile(`\beyJ[A-Za-z0-9_\-]{8,}\.eyJ[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}`), any: []string{"eyJ"}},
	// Authorization headers, also as quoted JSON/YAML keys and values
	// ("Authorization": "Bearer ..."), with or without a scheme word.
	{re: regexp.MustCompile(`(?i)(authorization["']?\s*[:=]\s*["']?(?:(?:bearer|basic|token|digest|negotiate|ntlm|apikey|api-key|key)\s+)?)[A-Za-z0-9._~+/=\-]{8,}`), keepGroup: 1, anyFold: []string{"authorization"}},
	// URLs with embedded credentials: scheme://user:pass@host, where the
	// user may be empty (redis://:pass@host). The password may contain '/',
	// but not '?' or '#', which only appear after the host.
	{re: regexp.MustCompile(`([a-zA-Z][a-zA-Z0-9+.\-]*://[^/\s:@]*:)[^@\s?#]+(@[A-Za-z0-9\[])`), keepGroup: 2, any: []string{"://"}},
	// Quoted values of secret-named keys, which may contain spaces.
	{re: regexp.MustCompile(`(?i)((?:api[_-]?key|secret|token|passwd|password|passphrase|pwd|access[_-]?key|private[_-]?key|client[_-]?secret)[A-Za-z0-9_\-]*["']?\s*[:=]\s*)(?:"[^"\n]{4,}"|'[^'\n]{4,}')`), keepGroup: 1, anyFold: secretKeyWords},
	// Quoted values of keys that end in PASS (DB_PASS="a b c").
	{re: regexp.MustCompile(`(?i)(\b[A-Za-z0-9_\-]*pass["']?\s*[:=]\s*)(?:"[^"\n]{1,}"|'[^'\n]{1,}')`), keepGroup: 1, anyFold: []string{"pass"}},
	// Keys that end in PASS (DB_PASS, SMTP_PASS).
	{re: regexp.MustCompile(`(?i)(\b[A-Za-z0-9_\-]*pass["']?\s*[:=]\s*["']?)[^\s"',;]{6,}`), keepGroup: 1, anyFold: []string{"pass"}},
	// key=value / key: value assignments whose key names a secret.
	{re: regexp.MustCompile(`(?i)((?:api[_-]?key|secret|token|passwd|password|pwd|access[_-]?key|private[_-]?key|client[_-]?secret|auth)[A-Za-z0-9_\-]*["']?\s*[:=]\s*["']?)[^\s"',;]{6,}`), keepGroup: 1, anyFold: append(append([]string(nil), secretKeyWords...), "auth")},
}

// Redact replaces likely secrets in s with Redacted. It is deliberately
// conservative about what it keeps: false positives only cost readability,
// false negatives could leak credentials.
func Redact(s string) string {
	if s == "" {
		return s
	}
	folded, foldedFor := "", ""
	fold := func() string {
		if foldedFor != s || folded == "" {
			folded, foldedFor = foldASCII(s), s
		}
		return folded
	}
	for _, r := range redactRules {
		if !r.mayMatch(s, fold) {
			continue
		}
		s = r.apply(s)
	}
	return s
}

func (r redactRule) apply(s string) string {
	switch r.keepGroup {
	case 1:
		return r.re.ReplaceAllString(s, "${1}"+Redacted)
	case 2:
		return r.re.ReplaceAllString(s, "${1}"+Redacted+"${2}")
	}
	return r.re.ReplaceAllString(s, Redacted)
}

// ContainsSecret reports whether s contains material that Redact would remove.
func ContainsSecret(s string) bool {
	folded := ""
	fold := func() string {
		if folded == "" {
			folded = foldASCII(s)
		}
		return folded
	}
	for _, r := range redactRules {
		if r.mayMatch(s, fold) && r.re.MatchString(s) {
			return true
		}
	}
	return false
}

// RedactEnv returns a copy of an environment list (KEY=VALUE) safe to log:
// values are always hidden, only names are kept.
func RedactEnv(env []string) []string {
	out := make([]string, 0, len(env))
	for _, kv := range env {
		k, _, _ := strings.Cut(kv, "=")
		out = append(out, k+"="+Redacted)
	}
	return out
}
