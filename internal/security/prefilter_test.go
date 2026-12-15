package security

import (
	"strings"
	"testing"
)

// redactUnfiltered is Redact without the literal prefilters: every rule's
// regular expression runs on every input.
func redactUnfiltered(s string) string {
	for _, r := range redactRules {
		s = r.apply(s)
	}
	return s
}

func containsUnfiltered(s string) bool {
	for _, r := range redactRules {
		if r.re.MatchString(s) {
			return true
		}
	}
	return false
}

// TestPrefilterNeverChangesResults checks that skipping rules by their
// required literals gives exactly the result of running every rule,
// including for the non-ASCII runes that case-fold to ASCII letters.
func TestPrefilterNeverChangesResults(t *testing.T) {
	samples := []string{
		"", "plain code without anything", "func main() { fmt.Println(1) }",
		"-----BEGIN RSA PRIVATE KEY-----\nMIIabc\n-----END RSA PRIVATE KEY-----",
		"-----BEGIN OPENSSH PRIVATE KEY-----\nabc",
		"key: sk-ant-api03-abcdefghijklmnopqrstuvwxyz", "sk-proj-abcdefghijklmnopqrstuvwxyz0123",
		"sk_live_abcdefghijklmnop1234", "rk_test_abcdefghijklmnop1234", "whsec_abcdefghijklmnop1234",
		"ghp_" + strings.Repeat("a", 36), "gho_" + strings.Repeat("B", 36), "github_pat_" + strings.Repeat("c", 50),
		"glpat-abcdefghijklmnopqrstuv", "xoxb-1234567890-abcdef", "AKIAABCDEFGHIJKLMNOP", "ASIAABCDEFGHIJKLMNOP",
		"AIza" + strings.Repeat("d", 35), "ya29.abcdefghijklmnopqrstuvwxyz",
		"eyJhbGciOiJIUzI1.eyJzdWIiOiIxMjM0.abcdefghijk",
		"Authorization: Bearer abcdefghijklmnop", "AUTHORIZATION=token abcdefghijk",
		"https://user:p4ssw0rd@example.com/x", "postgres://admin:s3cr3t/x@db:5432",
		`api_key = "abc def ghi"`, `API-KEY: 'quoted value'`, `client_secret="xyz12345"`,
		"DB_PASS=hunter22", "smtp_pass: 'abcdefg'", "password = correcthorse", "PWD=abcdefgh",
		"auth_token: abcdefghij", "AuthHeader=abcdefghij", "access-key=AKIAXXXXXXXX",
		// Runes that fold to ASCII letters under (?i).
		"\u212aEY=abcdefghij", "api_\u212aey: 'quoted value'", "pa\u017f\u017f=abcdefghij",
		"DB_PA\u017fS=hunter22", "AUTHORIZATION: Bearer abcdefghijk", "\u017fecret=abcdefghij",
		"to\u212aen=abcdefghij", "authori\u017fation: token abcdefghijk",
		"comment: the key is in the vault", "token", "secret:", "pass", "passport = 'visa1234'",
	}
	// Combine samples pairwise so later rules see earlier replacements.
	var inputs []string
	inputs = append(inputs, samples...)
	for _, a := range samples {
		for _, b := range samples[:12] {
			inputs = append(inputs, a+"\n"+b, b+" "+a)
		}
	}
	for _, in := range inputs {
		if got, want := Redact(in), redactUnfiltered(in); got != want {
			t.Errorf("Redact(%q) = %q, want %q", in, got, want)
		}
		if got, want := ContainsSecret(in), containsUnfiltered(in); got != want {
			t.Errorf("ContainsSecret(%q) = %v, want %v", in, got, want)
		}
	}
}

func FuzzPrefilterEquivalence(f *testing.F) {
	for _, s := range []string{"DB_PASS=hunter22", "pa\u017f\u017f=abcdefghij", "\u212aEY=abcdefghij", "x://a:b@c"} {
		f.Add(s)
	}
	f.Fuzz(func(t *testing.T, s string) {
		if got, want := Redact(s), redactUnfiltered(s); got != want {
			t.Fatalf("Redact(%q) = %q, want %q", s, got, want)
		}
		if got, want := ContainsSecret(s), containsUnfiltered(s); got != want {
			t.Fatalf("ContainsSecret(%q) = %v, want %v", s, got, want)
		}
	})
}
