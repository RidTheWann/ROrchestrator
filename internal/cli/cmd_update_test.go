package cli

import (
	"archive/tar"
	"archive/zip"
	"bytes"
	"compress/gzip"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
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

func TestSemverPrereleasePrecedence(t *testing.T) {
	// Ascending order per semver 2.0.0 section 11.
	order := []string{
		"1.0.0-alpha", "1.0.0-alpha.1", "1.0.0-alpha.beta", "1.0.0-beta", "1.0.0-beta.2",
		"1.0.0-beta.11", "1.0.0-rc.1", "1.0.0-rc.2", "1.0.0-rc.10", "1.0.0",
	}
	for i := range order {
		for j := range order {
			if got, want := isNewerVersion(order[i], order[j]), j > i; got != want {
				t.Errorf("isNewerVersion(%q, %q) = %v, want %v", order[i], order[j], got, want)
			}
		}
	}
	if !isNewerVersion("v1.3.1-rc.1", "v1.3.1-rc.2") || isNewerVersion("v1.3.1-rc.2", "v1.3.1-rc.1") {
		t.Error("rc.1 -> rc.2 must be an update, rc.2 -> rc.1 not")
	}
	if !isNewerVersion("1.0.0-rc.99999999999999999999", "1.0.0-rc.100000000000000000000") {
		t.Error("numeric identifiers beyond uint64 must still compare numerically")
	}
}

func TestExtractRejectsOversizedBinary(t *testing.T) {
	old := maxExtractBytes
	maxExtractBytes = 16
	defer func() { maxExtractBytes = old }()
	for _, isZip := range []bool{false, true} {
		archive := buildTestReleaseArchive(t, isZip, strings.Repeat("x", 32), "small")
		if _, err := extractReleaseBinaries(archive, isZip); err == nil || !strings.Contains(err.Error(), "safety limit") {
			t.Errorf("zip=%v: oversized binary must fail, got %v", isZip, err)
		}
		archive = buildTestReleaseArchive(t, isZip, "small-ro", "small-rorch")
		if bins, err := extractReleaseBinaries(archive, isZip); err != nil || len(bins) != 2 {
			t.Errorf("zip=%v: small archive: %v %v", isZip, bins, err)
		}
	}
	// A size header that understates the content is caught while reading.
	if _, err := readCapped(strings.NewReader(strings.Repeat("y", 17)), "RO"); err == nil {
		t.Error("readCapped must fail beyond the limit instead of truncating")
	}
	if data, err := readCapped(strings.NewReader(strings.Repeat("y", 16)), "RO"); err != nil || len(data) != 16 {
		t.Errorf("readCapped at the limit: %d %v", len(data), err)
	}
}

func writeBins(t *testing.T, dir, prefix string) map[string][]byte {
	t.Helper()
	bins := map[string][]byte{}
	for _, name := range releaseBinaryNames() {
		bins[name] = []byte(prefix + "-" + name)
		if prefix == "old" {
			if err := os.WriteFile(filepath.Join(dir, name), bins[name], 0o755); err != nil {
				t.Fatal(err)
			}
		}
	}
	return bins
}

func assertBins(t *testing.T, dir, prefix string) {
	t.Helper()
	for _, name := range releaseBinaryNames() {
		data, err := os.ReadFile(filepath.Join(dir, name))
		if err != nil || string(data) != prefix+"-"+name {
			t.Errorf("%s = %q (%v), want %q", name, data, err, prefix+"-"+name)
		}
	}
	entries, _ := os.ReadDir(dir)
	if len(entries) != len(releaseBinaryNames()) {
		var names []string
		for _, e := range entries {
			names = append(names, e.Name())
		}
		t.Errorf("leftover files in install dir: %v", names)
	}
}

func TestInstallBinariesRollsBackWhenSecondSwapFails(t *testing.T) {
	dir := t.TempDir()
	writeBins(t, dir, "old")
	newBins := writeBins(t, dir, "new")
	second := releaseBinaryNames()[1]
	renameFile = func(from, to string) error {
		if filepath.Base(to) == second {
			return fmt.Errorf("simulated failure")
		}
		return os.Rename(from, to)
	}
	defer func() { renameFile = os.Rename }()
	err := installBinaries(dir, newBins)
	if err == nil || !strings.Contains(err.Error(), "previous binaries restored") {
		t.Fatalf("installBinaries error = %v", err)
	}
	assertBins(t, dir, "old")

	renameFile = os.Rename
	if err := installBinaries(dir, newBins); err != nil {
		t.Fatal(err)
	}
	if runtime.GOOS != "windows" {
		assertBins(t, dir, "new")
	}
}

func TestInstallBinariesFreshDirAndStaleBackups(t *testing.T) {
	dir := t.TempDir()
	newBins := writeBins(t, dir, "new")
	if err := installBinaries(dir, newBins); err != nil {
		t.Fatal(err)
	}
	assertBins(t, dir, "new")

	ro := releaseBinaryNames()[0]
	for _, stale := range []string{ro + ".old", ro + ".old.12345"} {
		if err := os.WriteFile(filepath.Join(dir, stale), []byte("stale"), 0o755); err != nil {
			t.Fatal(err)
		}
	}
	removeStaleBackups(dir)
	assertBins(t, dir, "new")
}

func TestReleaseFallbackVerifiesTag(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/o/r/releases/tag/v1.2.3":
			w.WriteHeader(http.StatusOK)
		case "/o/r/releases/latest":
			w.Header().Set("Location", "https://github.com/o/r/releases/tag/v1.2.4")
			w.WriteHeader(http.StatusFound)
		default:
			http.NotFound(w, r)
		}
	}))
	client := srv.Client()
	ctx := context.Background()

	rel, err := fetchReleaseViaRedirect(ctx, client, srv.URL, "o/r", "1.2.3")
	if err != nil || rel.TagName != "v1.2.3" {
		t.Fatalf("existing tag: %+v %v", rel, err)
	}
	if rel, err := fetchReleaseViaRedirect(ctx, client, srv.URL, "o/r", "v99.99.99"); err == nil || !errors.Is(err, errReleaseNotFound) {
		t.Fatalf("missing tag must fail, got %+v %v", rel, err)
	}
	if rel, err := fetchReleaseViaRedirect(ctx, client, srv.URL, "o/r", ""); err != nil || rel.TagName != "v1.2.4" {
		t.Fatalf("latest: %+v %v", rel, err)
	}
	srv.Close()
	// Offline: the fallback must not invent a release.
	if rel, err := fetchReleaseViaRedirect(ctx, client, srv.URL, "o/r", "v99.99.99"); err == nil {
		t.Fatalf("offline fallback returned %+v", rel)
	}
}

func TestUpdateCheckUnknownVersionReportsError(t *testing.T) {
	srv := httptest.NewServer(http.NotFoundHandler())
	defer srv.Close()
	t.Setenv("RORCH_UPDATE_API_BASE", srv.URL)
	t.Setenv("RORCH_INSTALL_DIR", t.TempDir())
	r := runCLI(t, "update", "--check", "--version", "v99.99.99")
	if r.code == ExitOK || strings.Contains(r.stdout, "Update available") || !strings.Contains(r.stderr, "release not found") {
		t.Fatalf("update --check of a missing release: %+v", r)
	}
}
