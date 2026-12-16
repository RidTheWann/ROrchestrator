package cache

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/security"
)

const (
	entrySchemaName    = "rorch.cache.entry"
	entrySchemaVersion = 1
)

// Sentinel errors returned by cache operations.
var (
	ErrCorruptEntry   = errors.New("corrupt cache entry")
	ErrSecretExcluded = errors.New("refusing to cache sensitive or secret material")
	ErrInvalidKey     = errors.New("invalid cache key")
)

// Metadata describes a cached artifact without exposing its payload.
type Metadata struct {
	Key              string            `json:"key"`
	ArtifactType     ArtifactType      `json:"artifact_type"`
	SchemaVersion    int               `json:"schema_version"`
	GeneratorVersion string            `json:"generator_version"`
	Namespace        string            `json:"namespace,omitempty"`
	InputHash        string            `json:"input_hash,omitempty"`
	ConfigHash       string            `json:"config_hash,omitempty"`
	Dependencies     map[string]string `json:"dependencies,omitempty"`
	CreatedAt        time.Time         `json:"created_at"`
	LastAccessedAt   time.Time         `json:"last_accessed_at"`
	ExpiresAt        time.Time         `json:"expires_at,omitempty"`
	PayloadBytes     int64             `json:"payload_bytes"`
	PayloadSHA256    string            `json:"payload_sha256"`
	HitCount         int64             `json:"hit_count,omitempty"`
}

// IsExpired reports whether the entry has expired at now.
func (m Metadata) IsExpired(now time.Time) bool {
	return !m.ExpiresAt.IsZero() && now.After(m.ExpiresAt)
}

// Entry is the persisted on-disk representation of one cached artifact.
type Entry struct {
	Meta    Metadata        `json:"meta"`
	Payload json.RawMessage `json:"payload"`
}

// VerifyIntegrity validates entry structure, key format, and payload SHA-256.
// The JSON payload is compacted before hashing because WriteVersionedJSON
// pretty-prints the envelope on disk.
func (e *Entry) VerifyIntegrity(expectedKey string) error {
	if e == nil {
		return fmt.Errorf("%w: nil entry", ErrCorruptEntry)
	}
	if err := checkMeta(e.Meta, expectedKey); err != nil {
		return err
	}
	if len(e.Payload) == 0 {
		return fmt.Errorf("%w: empty payload", ErrCorruptEntry)
	}
	var compact bytes.Buffer
	if err := json.Compact(&compact, e.Payload); err != nil {
		return fmt.Errorf("%w: invalid json payload: %v", ErrCorruptEntry, err)
	}
	if int64(compact.Len()) != e.Meta.PayloadBytes {
		return fmt.Errorf("%w: payload length mismatch (%d != %d)", ErrCorruptEntry, compact.Len(), e.Meta.PayloadBytes)
	}
	actual := HashBytes(compact.Bytes())
	if actual != e.Meta.PayloadSHA256 {
		return fmt.Errorf("%w: payload checksum mismatch", ErrCorruptEntry)
	}
	return nil
}

// checkMeta validates the structure of entry metadata (key format, key
// match and required fields) without looking at the payload.
func checkMeta(m Metadata, expectedKey string) error {
	if !IsValidKey(m.Key) {
		return fmt.Errorf("%w: malformed key", ErrCorruptEntry)
	}
	if expectedKey != "" && m.Key != expectedKey {
		return fmt.Errorf("%w: key mismatch (%s != %s)", ErrCorruptEntry, ShortKey(m.Key), ShortKey(expectedKey))
	}
	if m.ArtifactType == "" || m.SchemaVersion < 1 || m.GeneratorVersion == "" {
		return fmt.Errorf("%w: incomplete metadata", ErrCorruptEntry)
	}
	return nil
}

// InspectItem is a redacted, metadata-only summary safe for CLI inspection.
type InspectItem struct {
	Key              string       `json:"key"`
	ShortKey         string       `json:"short_key"`
	ArtifactType     ArtifactType `json:"artifact_type"`
	SchemaVersion    int          `json:"schema_version"`
	GeneratorVersion string       `json:"generator_version"`
	Namespace        string       `json:"namespace,omitempty"`
	DependencyCount  int          `json:"dependency_count"`
	SizeBytes        int64        `json:"size_bytes"`
	PayloadBytes     int64        `json:"payload_bytes"`
	CreatedAt        time.Time    `json:"created_at"`
	LastAccessedAt   time.Time    `json:"last_accessed_at"`
	ExpiresAt        time.Time    `json:"expires_at,omitempty"`
	Expired          bool         `json:"expired"`
}

// sensitiveKeyNames are JSON object keys that indicate credentials or secrets.
var sensitiveKeyNames = map[string]bool{
	"api_key": true, "apikey": true,
	"secret": true, "client_secret": true, "secret_key": true,
	"password": true, "passwd": true, "pwd": true,
	"private_key": true, "privatekey": true,
	"access_token": true, "refresh_token": true, "oauth_token": true,
	"session_token": true, "id_token": true, "auth_token": true,
	"credentials": true, "authorization": true,
}

// checkNoSecrets verifies that neither the key spec nor the serialized payload
// contains credentials, private keys, tokens, or secret file paths.
func checkNoSecrets(spec KeySpec, payload []byte) error {
	if spec.Namespace != "" && security.IsSecretPath(spec.Namespace) {
		return fmt.Errorf("%w: namespace %q is a secret path", ErrSecretExcluded, spec.Namespace)
	}
	for dep := range spec.Dependencies {
		if security.IsSecretPath(dep) {
			return fmt.Errorf("%w: dependency %q is a secret path", ErrSecretExcluded, dep)
		}
	}
	var decoded any
	if err := json.Unmarshal(payload, &decoded); err != nil {
		// Fallback to raw string check if payload is not JSON.
		if security.ContainsSecret(string(payload)) {
			return fmt.Errorf("%w: payload matches secret pattern", ErrSecretExcluded)
		}
		return nil
	}
	if valueContainsSecret("", decoded) {
		return fmt.Errorf("%w: payload contains sensitive material", ErrSecretExcluded)
	}
	return nil
}

func valueContainsSecret(key string, v any) bool {
	switch x := v.(type) {
	case string:
		if x == "" || x == security.Redacted {
			return false
		}
		if sensitiveKeyNames[strings.ToLower(strings.TrimSpace(key))] {
			return true
		}
		return security.ContainsSecret(x)
	case []any:
		for _, item := range x {
			if valueContainsSecret("", item) {
				return true
			}
		}
	case map[string]any:
		for k, val := range x {
			if valueContainsSecret(k, val) {
				return true
			}
		}
	}
	return false
}
