package security

import (
	"strings"
	"testing"
)

func TestRedactClosesKnownGaps(t *testing.T) {
	cases := []struct{ name, in, secret string }{
		{"pgp private key", "-----BEGIN PGP PRIVATE KEY BLOCK-----\nlQOYBGXsecretmaterial\n-----END PGP PRIVATE KEY BLOCK-----", "lQOYBGXsecretmaterial"},
		{"url password with slash", "postgres://app:s3cr/et9x@db.internal:5432/app", "s3cr/et9x"},
		{"DB_PASS", "DB_PASS=hunter2hunter2", "hunter2hunter2"},
		{"stripe live key", "key: sk_live_51HxAbCdEfGhIjKlMnOp", "sk_live_51HxAbCdEfGhIjKlMnOp"},
		{"stripe webhook secret", "whsec_AbCdEfGhIjKlMnOpQrStUv", "whsec_AbCdEfGhIjKlMnOpQrStUv"},
		{"quoted multi-word password", `password = "correct horse battery staple"`, "horse battery staple"},
		{"single-quoted secret", `client_secret: 'two words here'`, "words here"},
	}
	for _, c := range cases {
		out := Redact(c.in)
		if strings.Contains(out, c.secret) {
			t.Errorf("%s: secret survived: %q", c.name, out)
		}
		if !ContainsSecret(c.in) {
			t.Errorf("%s: ContainsSecret = false", c.name)
		}
	}
}

func TestRedactKeepsOrdinaryText(t *testing.T) {
	for _, s := range []string{
		"see https://example.com:8080/path?email=a@b.com",
		"passthrough = true",
		"git push origin main",
		"http://localhost:3000/api",
	} {
		if out := Redact(s); out != s {
			t.Errorf("Redact(%q) = %q, want unchanged", s, out)
		}
	}
}
