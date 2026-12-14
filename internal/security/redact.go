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
}

// Rules are ordered from most to least specific.
var redactRules = []redactRule{
	{re: regexp.MustCompile(`-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?(-----END [A-Z0-9 ]*PRIVATE KEY-----|$)`)},
	{re: regexp.MustCompile(`\bsk-ant-[A-Za-z0-9_\-]{16,}`)},
	{re: regexp.MustCompile(`\bsk-(?:proj-)?[A-Za-z0-9_\-]{20,}`)},
	{re: regexp.MustCompile(`\bgh[pousr]_[A-Za-z0-9]{30,}`)},
	{re: regexp.MustCompile(`\bgithub_pat_[A-Za-z0-9_]{40,}`)},
	{re: regexp.MustCompile(`\bglpat-[A-Za-z0-9_\-]{20,}`)},
	{re: regexp.MustCompile(`\bxox[abposr]-[A-Za-z0-9\-]{10,}`)},
	{re: regexp.MustCompile(`\b(?:AKIA|ASIA)[0-9A-Z]{16}\b`)},
	{re: regexp.MustCompile(`\bAIza[0-9A-Za-z_\-]{35}\b`)},
	{re: regexp.MustCompile(`\bya29\.[0-9A-Za-z_\-]{20,}`)},
	{re: regexp.MustCompile(`\beyJ[A-Za-z0-9_\-]{8,}\.eyJ[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}`)},
	// Authorization headers.
	{re: regexp.MustCompile(`(?i)(authorization\s*[:=]\s*(?:bearer|basic|token)\s+)[A-Za-z0-9._~+/=\-]{8,}`), keepGroup: 1},
	// URLs with embedded credentials: scheme://user:pass@host
	{re: regexp.MustCompile(`([a-zA-Z][a-zA-Z0-9+.\-]*://[^/\s:@]+:)[^@\s/]+(@)`), keepGroup: 2},
	// key=value / key: value assignments whose key names a secret.
	{re: regexp.MustCompile(`(?i)((?:api[_-]?key|secret|token|passwd|password|pwd|access[_-]?key|private[_-]?key|client[_-]?secret|auth)[A-Za-z0-9_\-]*["']?\s*[:=]\s*["']?)[^\s"',;]{6,}`), keepGroup: 1},
}

// Redact replaces likely secrets in s with Redacted. It is deliberately
// conservative about what it keeps: false positives only cost readability,
// false negatives could leak credentials.
func Redact(s string) string {
	if s == "" {
		return s
	}
	for _, r := range redactRules {
		switch r.keepGroup {
		case 0:
			s = r.re.ReplaceAllString(s, Redacted)
		case 1:
			s = r.re.ReplaceAllString(s, "${1}"+Redacted)
		case 2:
			s = r.re.ReplaceAllString(s, "${1}"+Redacted+"${2}")
		}
	}
	return s
}

// ContainsSecret reports whether s contains material that Redact would remove.
func ContainsSecret(s string) bool {
	for _, r := range redactRules {
		if r.re.MatchString(s) {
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
