package cli

import (
	"archive/tar"
	"archive/zip"
	"bytes"
	"compress/gzip"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
)

func buildTestReleaseArchive(t *testing.T, isZip bool, roBody, rorchBody string) []byte {
	t.Helper()
	var buf bytes.Buffer
	if isZip {
		zw := zip.NewWriter(&buf)
		for name, body := range map[string]string{"ROrchestrator/RO.exe": roBody, "ROrchestrator/rorch.exe": rorchBody} {
			w, err := zw.Create(name)
			if err != nil {
				t.Fatal(err)
			}
			if _, err := w.Write([]byte(body)); err != nil {
				t.Fatal(err)
			}
		}
		if err := zw.Close(); err != nil {
			t.Fatal(err)
		}
		return buf.Bytes()
	}

	gz := gzip.NewWriter(&buf)
	tw := tar.NewWriter(gz)
	for name, body := range map[string]string{"ROrchestrator/RO": roBody, "ROrchestrator/rorch": rorchBody} {
		if err := tw.WriteHeader(&tar.Header{
			Name: name,
			Mode: 0o755,
			Size: int64(len(body)),
		}); err != nil {
			t.Fatal(err)
		}
		if _, err := tw.Write([]byte(body)); err != nil {
			t.Fatal(err)
		}
	}
	if err := tw.Close(); err != nil {
		t.Fatal(err)
	}
	if err := gz.Close(); err != nil {
		t.Fatal(err)
	}
	return buf.Bytes()
}

func TestUpdateCheckInstallAndChecksumReject(t *testing.T) {
	isZip := runtime.GOOS == "windows"
	ext := ".tar.gz"
	if isZip {
		ext = ".zip"
	}
	archiveName := fmt.Sprintf("ROrchestrator_9.9.9_%s_%s%s", runtime.GOOS, runtime.GOARCH, ext)
	archiveBytes := buildTestReleaseArchive(t, isZip, "#!/bin/sh\necho RO-9.9.9\n", "#!/bin/sh\necho rorch-9.9.9\n")
	sum := sha256.Sum256(archiveBytes)
	validHash := hex.EncodeToString(sum[:])

	badChecksum := false
	var srv *httptest.Server
	srv = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/repos/RidTheWann/ROrchestrator/releases/latest", "/repos/RidTheWann/ROrchestrator/releases/tags/v9.9.9":
			rel := ghRelease{
				TagName: "v9.9.9",
				HTMLURL: "https://example.invalid/releases/v9.9.9",
				Assets: []ghAsset{
					{Name: archiveName, BrowserDownloadURL: srv.URL + "/dl/" + archiveName},
					{Name: "SHA256SUMS", BrowserDownloadURL: srv.URL + "/dl/SHA256SUMS"},
				},
			}
			_ = json.NewEncoder(w).Encode(rel)
		case "/dl/" + archiveName:
			_, _ = w.Write(archiveBytes)
		case "/dl/SHA256SUMS":
			h := validHash
			if badChecksum {
				h = strings.Repeat("0", 64)
			}
			_, _ = fmt.Fprintf(w, "%s  %s\n", h, archiveName)
		default:
			http.NotFound(w, r)
		}
	}))
	defer srv.Close()

	installDir := t.TempDir()
	t.Setenv("RORCH_UPDATE_API_BASE", srv.URL)
	t.Setenv("RORCH_INSTALL_DIR", installDir)

	// 1. --check reports update available without writing any files.
	r := runCLI(t, "update", "--check", "--json")
	if r.code != ExitOK {
		t.Fatalf("update --check: %+v", r)
	}
	m := decode(t, r)
	if m["update_available"] != true || m["updated"] != false || m["latest_version"] != "v9.9.9" {
		t.Fatalf("unexpected check JSON: %v", m)
	}
	if entries, _ := os.ReadDir(installDir); len(entries) != 0 {
		t.Fatalf("update --check must not write files: %v", entries)
	}

	// 2. Checksum mismatch must fail and leave installDir untouched.
	badChecksum = true
	r = runCLI(t, "update", "--version", "v9.9.9")
	if r.code == ExitOK || !strings.Contains(r.stderr, "SHA-256 mismatch") {
		t.Fatalf("expected checksum mismatch failure, got: %+v", r)
	}
	if entries, _ := os.ReadDir(installDir); len(entries) != 0 {
		t.Fatalf("failed checksum must not install files: %v", entries)
	}

	// 3. Valid checksum downloads, verifies, extracts, and installs both RO and rorch.
	badChecksum = false
	r = runCLI(t, "update", "--json")
	if r.code != ExitOK {
		t.Fatalf("update install: %+v", r)
	}
	m = decode(t, r)
	if m["updated"] != true || m["sha256"] != validHash {
		t.Fatalf("unexpected install JSON: %v", m)
	}
	roName, rorchName := "RO", "rorch"
	if isZip {
		roName, rorchName = "RO.exe", "rorch.exe"
	}
	for _, name := range []string{roName, rorchName} {
		data, err := os.ReadFile(filepath.Join(installDir, name))
		if err != nil || !strings.Contains(string(data), "9.9.9") {
			t.Fatalf("installed %s invalid: %q err=%v", name, string(data), err)
		}
	}
}

func TestSemverCompare(t *testing.T) {
	cases := []struct {
		cur, latest string
		want        bool
	}{
		{"0.3.0-dev", "v0.3.0", true},
		{"v0.3.0", "v0.3.0", false},
		{"v0.3.0", "v0.4.0", true},
		{"v0.4.0", "v0.3.0", false},
		{"0.4.0-dev", "v0.3.0", false},
		{"0.4.0-dev", "v0.4.0", true},
	}
	for _, tc := range cases {
		if got := isNewerVersion(tc.cur, tc.latest); got != tc.want {
			t.Errorf("isNewerVersion(%q, %q) = %v, want %v", tc.cur, tc.latest, got, tc.want)
		}
	}
}
