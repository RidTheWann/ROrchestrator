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

// Audit H3: JSON headers, URLs without a user name and quoted values with
// spaces under keys ending in PASS.
func TestRedactAuditH3(t *testing.T) {
	cases := []struct{ name, in, secret string }{
		{"json authorization header", `{"Authorization": "Bearer s3cr3tTokenValue123"}`, "s3cr3tTokenValue123"},
		{"json authorization single quotes", `headers = {'authorization': 'Bearer s3cr3tTokenValue123'}`, "s3cr3tTokenValue123"},
		{"yaml authorization", `Authorization: "Basic dXNlcjpwYXNzd29yZA=="`, "dXNlcjpwYXNzd29yZA=="},
		{"authorization without scheme", `"Authorization": "s3cr3tTokenValue123"`, "s3cr3tTokenValue123"},
		{"authorization other scheme", `Authorization: Digest s3cr3tTokenValue123`, "s3cr3tTokenValue123"},
		{"proxy-authorization", `Proxy-Authorization: Bearer s3cr3tTokenValue123`, "s3cr3tTokenValue123"},
		{"url with empty user", "redis://:hunter2pw@cache.internal:6379/0", "hunter2pw"},
		{"url with empty user, short password", "REDIS_URL=redis://:pw@cache:6379", ":pw@"},
		{"quoted DB_PASS with spaces", `DB_PASS="a b c"`, "a b c"},
		{"quoted DB_PASS longer", `DB_PASS="correct horse battery"`, "horse battery"},
		{"single-quoted SMTP_PASS", `SMTP_PASS: 'two words'`, "two words"},
		{"json db_pass", `{"db_pass": "x y z"}`, "x y z"},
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
	for _, s := range []string{
		"redis://cache.internal:6379/0",
		"see https://example.com:8080/path?email=a@b.com",
		"passthrough = \"enabled\"",
	} {
		if out := Redact(s); out != s {
			t.Errorf("Redact(%q) = %q, want unchanged", s, out)
		}
	}
}

func TestIsSecretPathDirectories(t *testing.T) {
	for _, p := range []string{".ssh", ".aws", ".gnupg", "secrets", "home/.ssh", "home/.ssh/", "deploy/secrets", `C:\Users\me\.aws`, ".kube", ".SSH"} {
		if !IsSecretPath(p) {
			t.Errorf("IsSecretPath(%q) = false", p)
		}
	}
	for _, p := range []string{"internal", "docs", "secret-santa", ".github", "ssh"} {
		if IsSecretPath(p) {
			t.Errorf("IsSecretPath(%q) = true", p)
		}
	}
}
