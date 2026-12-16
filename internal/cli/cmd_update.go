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
	"io"
	"net/http"
	"os"
	"path/filepath"
	"runtime"
	"sort"
	"strconv"
	"strings"
	"time"

	"github.com/RidTheWann/ROrchestrator/internal/version"
)

const (
	defaultUpdateRepo    = "RidTheWann/ROrchestrator"
	defaultGitHubAPIBase = "https://api.github.com"
	maxArchiveBytes      = 128 << 20 // 128 MiB safety cap
	maxChecksumBytes     = 1 << 20   // 1 MiB
)

// githubWebBase is the GitHub web host used when the API is rate limited (a
// variable so tests can point it at a local server).
var githubWebBase = "https://github.com"

// errReleaseNotFound reports that the requested release does not exist.
var errReleaseNotFound = errors.New("release not found")

// maxExtractBytes caps one binary extracted from a release archive (a
// variable so tests can lower it).
var maxExtractBytes int64 = maxArchiveBytes

// renameFile is os.Rename (a variable so tests can make a swap fail).
var renameFile = os.Rename

type ghRelease struct {
	TagName string    `json:"tag_name"`
	HTMLURL string    `json:"html_url"`
	Assets  []ghAsset `json:"assets"`
}

type ghAsset struct {
	Name               string `json:"name"`
	BrowserDownloadURL string `json:"browser_download_url"`
}

type updateCheckResult struct {
	CurrentVersion  string `json:"current_version"`
	LatestVersion   string `json:"latest_version"`
	UpdateAvailable bool   `json:"update_available"`
	ReleaseURL      string `json:"release_url,omitempty"`
	Updated         bool   `json:"updated"`
	InstallDir      string `json:"install_dir,omitempty"`
	Checksum        string `json:"sha256,omitempty"`
}

func (a *App) cmdUpdate(ctx context.Context, args []string) error {
	fs := a.newFlags("update", "update [--check] [--version vX.Y.Z] [--json]")
	checkOnly := fs.Bool("check", false, "Check for updates without modifying installed binaries")
	targetVer := fs.String("version", "", "Specific release tag to install (e.g. v0.7.0)")
	jsonFlag := fs.Bool("json", false, "Output JSON")
	if _, err := parse(fs, args); err != nil {
		return err
	}
	if *jsonFlag {
		a.jsonOut = true
	}

	repo := os.Getenv("RORCH_REPO")
	if repo == "" {
		repo = defaultUpdateRepo
	}
	apiBase := strings.TrimRight(os.Getenv("RORCH_UPDATE_API_BASE"), "/")
	if apiBase == "" {
		apiBase = defaultGitHubAPIBase
	}

	relURL := fmt.Sprintf("%s/repos/%s/releases/latest", apiBase, repo)
	if *targetVer != "" {
		tag := *targetVer
		if !strings.HasPrefix(tag, "v") {
			tag = "v" + tag
		}
		relURL = fmt.Sprintf("%s/repos/%s/releases/tags/%s", apiBase, repo, tag)
	}

	client := &http.Client{Timeout: 2 * time.Minute}
	rel, err := fetchRelease(ctx, client, relURL)
	if err != nil {
		// Fall back to GitHub web redirect when unauthenticated api.github.com
		// hits its 60 req/hr IP rate limit (only for default GitHub host). A
		// release the API reports as missing is missing: no fallback.
		if apiBase == defaultGitHubAPIBase && !errors.Is(err, errReleaseNotFound) {
			if fallbackRel, ferr := fetchReleaseViaRedirect(ctx, client, githubWebBase, repo, *targetVer); ferr == nil {
				rel, err = fallbackRel, nil
			}
		}
		if err != nil {
			return err
		}
	}
	if rel.TagName == "" {
		return fmt.Errorf("release metadata did not contain a tag name")
	}

	avail := isNewerVersion(version.Version, rel.TagName)
	res := updateCheckResult{
		CurrentVersion:  version.Version,
		LatestVersion:   rel.TagName,
		UpdateAvailable: avail,
		ReleaseURL:      rel.HTMLURL,
	}

	if *checkOnly || (!avail && *targetVer == "") {
		if a.jsonOut {
			return a.printJSON(res)
		}
		if avail {
			a.out.Println(fmt.Sprintf("Update available: %s → %s", a.out.Dim(version.Version), a.out.Green(rel.TagName)))
			if rel.HTMLURL != "" {
				a.out.Println("  Release: " + rel.HTMLURL)
			}
			a.out.Println(fmt.Sprintf("  Run `%s update` to download, verify SHA-256, and install.", a.binaryName()))
		} else {
			a.out.Println(fmt.Sprintf("ROrchestrator is up to date (%s).", a.out.Green(version.Version)))
		}
		return nil
	}

	verNoV := strings.TrimPrefix(rel.TagName, "v")
	ext := ".tar.gz"
	if runtime.GOOS == "windows" {
		ext = ".zip"
	}
	archiveName := fmt.Sprintf("ROrchestrator_%s_%s_%s%s", verNoV, runtime.GOOS, runtime.GOARCH, ext)

	var archiveURL, checksumURL string
	for _, asset := range rel.Assets {
		switch asset.Name {
		case archiveName:
			archiveURL = asset.BrowserDownloadURL
		case "SHA256SUMS":
			checksumURL = asset.BrowserDownloadURL
		}
	}
	if archiveURL == "" && apiBase == defaultGitHubAPIBase && len(rel.Assets) == 0 {
		baseDL := fmt.Sprintf("https://github.com/%s/releases/download/%s", repo, rel.TagName)
		archiveURL = baseDL + "/" + archiveName
		checksumURL = baseDL + "/SHA256SUMS"
	}
	if archiveURL == "" {
		return fmt.Errorf("release %s does not include archive %q for %s/%s", rel.TagName, archiveName, runtime.GOOS, runtime.GOARCH)
	}
	if checksumURL == "" {
		return fmt.Errorf("release %s is missing SHA256SUMS; refusing to install unverified binaries", rel.TagName)
	}

	if !a.jsonOut {
		a.out.Println(fmt.Sprintf("Downloading %s (%s)...", archiveName, rel.TagName))
	}
	archiveBytes, err := httpDownloadBytes(ctx, client, archiveURL, maxArchiveBytes)
	if err != nil {
		return fmt.Errorf("download %s: %w", archiveName, err)
	}
	checksumBytes, err := httpDownloadBytes(ctx, client, checksumURL, maxChecksumBytes)
	if err != nil {
		return fmt.Errorf("download SHA256SUMS: %w", err)
	}

	expectedHash, ok := lookupSHA256(string(checksumBytes), archiveName)
	if !ok {
		return fmt.Errorf("no SHA-256 entry for %q in SHA256SUMS; aborting", archiveName)
	}
	sum := sha256.Sum256(archiveBytes)
	actualHash := hex.EncodeToString(sum[:])
	if !strings.EqualFold(actualHash, expectedHash) {
		return fmt.Errorf("SHA-256 mismatch for %s: expected %s, got %s", archiveName, expectedHash, actualHash)
	}

	bins, err := extractReleaseBinaries(archiveBytes, runtime.GOOS == "windows")
	if err != nil {
		return fmt.Errorf("extract %s: %w", archiveName, err)
	}

	installDir := os.Getenv("RORCH_INSTALL_DIR")
	if installDir == "" {
		exe, err := os.Executable()
		if err != nil {
			return fmt.Errorf("locate current executable: %w", err)
		}
		if resolved, err := filepath.EvalSymlinks(exe); err == nil {
			exe = resolved
		}
		installDir = filepath.Dir(exe)
	}
	if err := os.MkdirAll(installDir, 0o755); err != nil {
		return fmt.Errorf("create install dir %s: %w", installDir, err)
	}
	removeStaleBackups(installDir)

	if err := installBinaries(installDir, bins); err != nil {
		return err
	}

	res.Updated = true
	res.InstallDir = installDir
	res.Checksum = actualHash
	if a.jsonOut {
		return a.printJSON(res)
	}
	a.out.Println(a.out.Green(fmt.Sprintf("Updated ROrchestrator to %s in %s", rel.TagName, installDir)))
	a.out.Println(a.out.Dim("  SHA-256 verified: " + actualHash))
	return nil
}

func fetchRelease(ctx context.Context, client *http.Client, url string) (*ghRelease, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, url, nil)
	if err != nil {
		return nil, err
	}
	req.Header.Set("Accept", "application/vnd.github+json")
	req.Header.Set("User-Agent", "ROrchestrator-Updater")
	resp, err := client.Do(req)
	if err != nil {
		return nil, fmt.Errorf("check releases: %w", err)
	}
	defer resp.Body.Close()
	if resp.StatusCode == http.StatusNotFound {
		return nil, fmt.Errorf("%w (%s)", errReleaseNotFound, url)
	}
	if resp.StatusCode != http.StatusOK {
		return nil, fmt.Errorf("GitHub API returned HTTP %d", resp.StatusCode)
	}
	var rel ghRelease
	if err := json.NewDecoder(io.LimitReader(resp.Body, 4<<20)).Decode(&rel); err != nil {
		return nil, fmt.Errorf("parse release metadata: %w", err)
	}
	return &rel, nil
}

// fetchReleaseViaRedirect resolves a release via the GitHub web host (which
// is not subject to api.github.com's 60 req/hr IP rate limit): the latest
// release from the /releases/latest redirect, a named one by checking that
// its release page exists.
func fetchReleaseViaRedirect(ctx context.Context, client *http.Client, webBase, repo, targetVer string) (*ghRelease, error) {
	webBase = strings.TrimRight(webBase, "/")
	if targetVer != "" {
		tag := targetVer
		if !strings.HasPrefix(tag, "v") {
			tag = "v" + tag
		}
		pageURL := fmt.Sprintf("%s/%s/releases/tag/%s", webBase, repo, tag)
		req, err := http.NewRequestWithContext(ctx, http.MethodHead, pageURL, nil)
		if err != nil {
			return nil, err
		}
		req.Header.Set("User-Agent", "ROrchestrator-Updater")
		resp, err := client.Do(req)
		if err != nil {
			return nil, err
		}
		resp.Body.Close()
		switch {
		case resp.StatusCode == http.StatusNotFound:
			return nil, fmt.Errorf("%w (%s)", errReleaseNotFound, pageURL)
		case resp.StatusCode != http.StatusOK:
			return nil, fmt.Errorf("check release %s: HTTP %d", tag, resp.StatusCode)
		}
		return &ghRelease{TagName: tag, HTMLURL: pageURL}, nil
	}
	noRedirect := *client
	noRedirect.CheckRedirect = func(*http.Request, []*http.Request) error {
		return http.ErrUseLastResponse
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodHead, fmt.Sprintf("%s/%s/releases/latest", webBase, repo), nil)
	if err != nil {
		return nil, err
	}
	req.Header.Set("User-Agent", "ROrchestrator-Updater")
	resp, err := noRedirect.Do(req)
	if err != nil {
		return nil, err
	}
	resp.Body.Close()
	loc := resp.Header.Get("Location")
	const marker = "/releases/tag/"
	idx := strings.Index(loc, marker)
	if idx < 0 {
		return nil, fmt.Errorf("could not resolve latest release tag from redirect")
	}
	tag := strings.TrimSpace(loc[idx+len(marker):])
	if tag == "" {
		return nil, fmt.Errorf("empty release tag in redirect")
	}
	return &ghRelease{
		TagName: tag,
		HTMLURL: loc,
	}, nil
}

func httpDownloadBytes(ctx context.Context, client *http.Client, url string, maxBytes int64) ([]byte, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, url, nil)
	if err != nil {
		return nil, err
	}
	req.Header.Set("User-Agent", "ROrchestrator-Updater")
	resp, err := client.Do(req)
	if err != nil {
		return nil, err
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		return nil, fmt.Errorf("HTTP %d", resp.StatusCode)
	}
	data, err := io.ReadAll(io.LimitReader(resp.Body, maxBytes+1))
	if err != nil {
		return nil, err
	}
	if int64(len(data)) > maxBytes {
		return nil, fmt.Errorf("download exceeded %d byte safety limit", maxBytes)
	}
	return data, nil
}

func lookupSHA256(sumsContent, filename string) (string, bool) {
	for _, line := range strings.Split(sumsContent, "\n") {
		fields := strings.Fields(strings.TrimSpace(line))
		if len(fields) < 2 {
			continue
		}
		h := strings.ToLower(fields[0])
		name := strings.TrimPrefix(fields[1], "*")
		if len(h) == 64 && name == filename {
			return h, true
		}
	}
	return "", false
}

func extractReleaseBinaries(archive []byte, isZip bool) (map[string][]byte, error) {
	want := map[string]bool{"RO": true, "rorch": true}
	if isZip {
		want = map[string]bool{"RO.exe": true, "rorch.exe": true}
	}
	out := map[string][]byte{}

	if isZip {
		zr, err := zip.NewReader(bytes.NewReader(archive), int64(len(archive)))
		if err != nil {
			return nil, err
		}
		for _, f := range zr.File {
			base := filepath.Base(f.Name)
			if !want[base] || f.FileInfo().IsDir() {
				continue
			}
			if f.UncompressedSize64 > uint64(maxExtractBytes) {
				return nil, fmt.Errorf("%s exceeds the %d byte safety limit", f.Name, maxExtractBytes)
			}
			rc, err := f.Open()
			if err != nil {
				return nil, err
			}
			data, err := readCapped(rc, f.Name)
			rc.Close()
			if err != nil {
				return nil, err
			}
			out[base] = data
		}
	} else {
		gz, err := gzip.NewReader(bytes.NewReader(archive))
		if err != nil {
			return nil, err
		}
		defer gz.Close()
		tr := tar.NewReader(gz)
		for {
			hdr, err := tr.Next()
			if err == io.EOF {
				break
			}
			if err != nil {
				return nil, err
			}
			if hdr.Typeflag != tar.TypeReg {
				continue
			}
			base := filepath.Base(hdr.Name)
			if !want[base] {
				continue
			}
			if hdr.Size > maxExtractBytes {
				return nil, fmt.Errorf("%s exceeds the %d byte safety limit", hdr.Name, maxExtractBytes)
			}
			data, err := readCapped(tr, hdr.Name)
			if err != nil {
				return nil, err
			}
			out[base] = data
		}
	}

	for name := range want {
		if len(out[name]) == 0 {
			return nil, fmt.Errorf("archive missing expected binary %q", name)
		}
	}
	return out, nil
}

// readCapped reads r fully, failing (instead of truncating) when it holds
// more than maxExtractBytes.
func readCapped(r io.Reader, name string) ([]byte, error) {
	data, err := io.ReadAll(io.LimitReader(r, maxExtractBytes+1))
	if err != nil {
		return nil, err
	}
	if int64(len(data)) > maxExtractBytes {
		return nil, fmt.Errorf("%s exceeds the %d byte safety limit", name, maxExtractBytes)
	}
	return data, nil
}

// releaseBinaryNames are the binaries an update installs, in install order.
func releaseBinaryNames() []string {
	if runtime.GOOS == "windows" {
		return []string{"RO.exe", "rorch.exe"}
	}
	return []string{"RO", "rorch"}
}

// backupSuffix names the previous binary kept during an update. On Windows a
// running executable cannot be replaced or deleted, only renamed, so the
// backup of the running binary stays until the next run removes it
// (cleanupStaleUpdateFiles).
const backupSuffix = ".old"

// installBinaries installs every binary in bins into dir as one unit: all
// new binaries are staged (written and synced) first, then swapped in; if a
// swap fails, the binaries already swapped are restored, so RO and rorch are
// never left at different versions.
func installBinaries(dir string, bins map[string][]byte) error {
	names := make([]string, 0, len(bins))
	for name := range bins {
		names = append(names, name)
	}
	sort.Strings(names)

	staged := map[string]string{}
	defer func() {
		for _, tmp := range staged {
			_ = os.Remove(tmp)
		}
	}()
	for _, name := range names {
		tmp, err := stageBinary(dir, bins[name])
		if err != nil {
			return fmt.Errorf("install %s: %w", name, err)
		}
		staged[name] = tmp
	}

	type swapped struct{ dst, backup string }
	var done []swapped
	for _, name := range names {
		dst := filepath.Join(dir, name)
		backup, err := swapInBinary(staged[name], dst)
		if err != nil {
			// Roll back in reverse order.
			var rbErrs []string
			for i := len(done) - 1; i >= 0; i-- {
				if rerr := restoreBinary(done[i].dst, done[i].backup); rerr != nil {
					rbErrs = append(rbErrs, rerr.Error())
				}
			}
			if len(rbErrs) > 0 {
				return fmt.Errorf("install %s: %w; rollback failed: %s", name, err, strings.Join(rbErrs, "; "))
			}
			return fmt.Errorf("install %s: %w (previous binaries restored)", name, err)
		}
		delete(staged, name)
		done = append(done, swapped{dst, backup})
	}
	for _, s := range done {
		if s.backup != "" {
			_ = os.Remove(s.backup) // fails on Windows for the running binary
		}
	}
	return nil
}

// stageBinary writes data to a new executable temporary file in dir.
func stageBinary(dir string, data []byte) (string, error) {
	tmp, err := os.CreateTemp(dir, ".rorch-update-*")
	if err != nil {
		return "", err
	}
	tmpPath := tmp.Name()
	fail := func(err error) (string, error) {
		tmp.Close()
		_ = os.Remove(tmpPath)
		return "", err
	}
	if _, err := tmp.Write(data); err != nil {
		return fail(err)
	}
	if err := tmp.Chmod(0o755); err != nil {
		return fail(err)
	}
	if err := tmp.Sync(); err != nil {
		return fail(err)
	}
	if err := tmp.Close(); err != nil {
		_ = os.Remove(tmpPath)
		return "", err
	}
	return tmpPath, nil
}

// swapInBinary moves the staged file tmp to dst, keeping the binary it
// replaces at the returned backup path ("" when dst did not exist).
func swapInBinary(tmp, dst string) (string, error) {
	if _, err := os.Lstat(dst); errors.Is(err, os.ErrNotExist) {
		return "", renameFile(tmp, dst)
	} else if err != nil {
		return "", err
	}
	backup := dst + backupSuffix
	if err := os.Remove(backup); err != nil && !errors.Is(err, os.ErrNotExist) {
		// A backup still in use (Windows): keep it and use a fresh name.
		backup = fmt.Sprintf("%s%s.%d", dst, backupSuffix, time.Now().UnixNano())
	}
	if runtime.GOOS != "windows" {
		// Keep dst in place while swapping: link a backup, then replace dst
		// atomically, so dst never disappears.
		if err := os.Link(dst, backup); err == nil {
			if err := renameFile(tmp, dst); err != nil {
				_ = os.Remove(backup)
				return "", err
			}
			return backup, nil
		}
	}
	// A running executable on Windows cannot be replaced but can be renamed.
	if err := os.Rename(dst, backup); err != nil {
		return "", err
	}
	if err := renameFile(tmp, dst); err != nil {
		_ = os.Rename(backup, dst)
		return "", err
	}
	return backup, nil
}

// restoreBinary undoes swapInBinary.
func restoreBinary(dst, backup string) error {
	if backup == "" {
		return os.Remove(dst)
	}
	if runtime.GOOS == "windows" {
		_ = os.Remove(dst)
	}
	return os.Rename(backup, dst)
}

// removeStaleBackups deletes backups of previous updates in dir (best
// effort: a backup that is still running on Windows stays).
func removeStaleBackups(dir string) {
	for _, name := range releaseBinaryNames() {
		base := filepath.Join(dir, name+backupSuffix)
		_ = os.Remove(base)
		if more, err := filepath.Glob(base + ".*"); err == nil {
			for _, m := range more {
				_ = os.Remove(m)
			}
		}
	}
}

// cleanupStaleUpdateFiles removes, on Windows, the backups an earlier update
// had to leave next to the running executable (they cannot be deleted while
// the old binary runs). Elsewhere updates remove their backups themselves.
func cleanupStaleUpdateFiles() {
	if runtime.GOOS != "windows" {
		return
	}
	exe, err := os.Executable()
	if err != nil {
		return
	}
	if resolved, err := filepath.EvalSymlinks(exe); err == nil {
		exe = resolved
	}
	removeStaleBackups(filepath.Dir(exe))
}

// isNewerVersion compares semver strings like "0.3.0-dev" vs "v0.3.0" or
// "v0.4.0", following semver precedence (including prerelease identifiers).
func isNewerVersion(current, latest string) bool {
	cMajor, cMinor, cPatch, cPre, cOK := parseSemver(current)
	lMajor, lMinor, lPatch, lPre, lOK := parseSemver(latest)
	if !cOK || !lOK {
		return strings.TrimPrefix(latest, "v") != strings.TrimPrefix(current, "v")
	}
	if lMajor != cMajor {
		return lMajor > cMajor
	}
	if lMinor != cMinor {
		return lMinor > cMinor
	}
	if lPatch != cPatch {
		return lPatch > cPatch
	}
	return comparePrerelease(lPre, cPre) > 0
}

// comparePrerelease compares two semver prerelease strings (without the
// "-"): a release ("") ranks above any prerelease; otherwise dot-separated
// identifiers are compared in order, numeric ones numerically and below
// alphanumeric ones, alphanumeric ones in ASCII order, and a longer list wins
// when all shared identifiers are equal (semver 2.0.0 section 11).
func comparePrerelease(a, b string) int {
	switch {
	case a == b:
		return 0
	case a == "":
		return 1
	case b == "":
		return -1
	}
	as, bs := strings.Split(a, "."), strings.Split(b, ".")
	for i := 0; i < len(as) && i < len(bs); i++ {
		x, y := as[i], bs[i]
		xNum, yNum := numericIdent(x), numericIdent(y)
		switch {
		case xNum && yNum:
			// Numeric identifiers have no leading zeros: longer is larger.
			x, y = strings.TrimLeft(x, "0"), strings.TrimLeft(y, "0")
			if len(x) != len(y) {
				if len(x) > len(y) {
					return 1
				}
				return -1
			}
			if x != y {
				if x > y {
					return 1
				}
				return -1
			}
		case xNum:
			return -1
		case yNum:
			return 1
		case x != y:
			if x > y {
				return 1
			}
			return -1
		}
	}
	switch {
	case len(as) > len(bs):
		return 1
	case len(as) < len(bs):
		return -1
	}
	return 0
}

// numericIdent reports whether a prerelease identifier is made only of digits.
func numericIdent(s string) bool {
	if s == "" {
		return false
	}
	for _, r := range s {
		if r < '0' || r > '9' {
			return false
		}
	}
	return true
}

func parseSemver(v string) (major, minor, patch int, pre string, ok bool) {
	v = strings.TrimSpace(strings.TrimPrefix(v, "v"))
	if i := strings.IndexByte(v, '+'); i >= 0 {
		v = v[:i]
	}
	if i := strings.IndexByte(v, '-'); i >= 0 {
		pre = v[i+1:]
		v = v[:i]
	}
	parts := strings.Split(v, ".")
	if len(parts) != 3 {
		return 0, 0, 0, "", false
	}
	var err error
	if major, err = strconv.Atoi(parts[0]); err != nil {
		return 0, 0, 0, "", false
	}
	if minor, err = strconv.Atoi(parts[1]); err != nil {
		return 0, 0, 0, "", false
	}
	if patch, err = strconv.Atoi(parts[2]); err != nil {
		return 0, 0, 0, "", false
	}
	return major, minor, patch, pre, true
}
