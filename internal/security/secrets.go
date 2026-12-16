package security

import (
	"path"
	"strings"
)

// secretNamePatterns are file-name globs (matched against the base name,
// case-insensitively) that must never be read into agent context.
var secretNamePatterns = []string{
	".env", ".env.*", "*.env", ".envrc",
	"*.pem", "*.key", "*.p12", "*.pfx", "*.jks", "*.keystore", "*.kdbx",
	"id_rsa*", "id_dsa*", "id_ecdsa*", "id_ed25519*",
	".netrc", "_netrc", ".npmrc", ".pypirc", ".pgpass", ".git-credentials",
	"credentials", "*credentials*.json", "*credentials*.yaml", "*credentials*.yml", "credentials.toml", "credentials.ini", "credentials.txt",
	"secrets.json", "secrets.yaml", "secrets.yml", "secrets.toml", "secrets.ini", "secrets.txt", "secrets.env", "secrets.properties",
	"secret.json", "secret.yaml", "secret.yml", "secret.txt", "*.secret", "*.secrets",
	"service-account*.json", "*serviceaccount*.json",
	"*.tfstate", "*.tfstate.*", "*.tfvars",
	"htpasswd", ".htpasswd", "shadow", "*.gpg", "*.asc",
}

// secretDirs are directory names whose contents are always excluded.
var secretDirs = []string{".ssh", ".gnupg", ".aws", ".azure", ".kube", ".docker", ".secrets", "secrets"}

// allowedEnvExamples are conventional template files that do not hold secrets.
var allowedEnvExamples = []string{".env.example", ".env.sample", ".env.template", ".env.dist"}

// IsSecretPath reports whether the slash-separated relative path p names a file
// that likely contains credentials, or a directory that holds such files
// (.ssh, .aws, .gnupg, secrets, ...), and must be excluded from agent context.
func IsSecretPath(p string) bool {
	p = strings.ToLower(strings.ReplaceAll(p, "\\", "/"))
	base := path.Base(p)
	for _, ok := range allowedEnvExamples {
		if base == ok {
			return false
		}
	}
	// Every segment, the last one included: a secret directory itself
	// (".ssh", "secrets") is secret, so walkers skip it without entering.
	for _, d := range strings.Split(strings.TrimSuffix(p, "/"), "/") {
		for _, sd := range secretDirs {
			if d == sd {
				return true
			}
		}
	}
	for _, pat := range secretNamePatterns {
		if m, _ := path.Match(pat, base); m {
			return true
		}
	}
	return false
}
