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
	"fmt"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"runtime"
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
		// hits its 60 req/hr IP rate limit (only for default GitHub host).
		if apiBase == defaultGitHubAPIBase {
			if fallbackRel, ferr := fetchReleaseViaRedirect(ctx, client, repo, *targetVer); ferr == nil {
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

	for name, data := range bins {
		if err := installBinaryAtomically(filepath.Join(installDir, name), data); err != nil {
			return fmt.Errorf("install %s: %w", name, err)
		}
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
		return nil, fmt.Errorf("release not found (%s)", url)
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

// fetchReleaseViaRedirect resolves the latest release tag via github.com's web
// redirect (which is not subject to api.github.com's 60 req/hr IP rate limit).
func fetchReleaseViaRedirect(ctx context.Context, client *http.Client, repo, targetVer string) (*ghRelease, error) {
	if targetVer != "" {
		tag := targetVer
		if !strings.HasPrefix(tag, "v") {
			tag = "v" + tag
		}
		return &ghRelease{
			TagName: tag,
			HTMLURL: fmt.Sprintf("https://github.com/%s/releases/tag/%s", repo, tag),
		}, nil
	}
	noRedirect := *client
	noRedirect.CheckRedirect = func(*http.Request, []*http.Request) error {
		return http.ErrUseLastResponse
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodHead, fmt.Sprintf("https://github.com/%s/releases/latest", repo), nil)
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
			rc, err := f.Open()
			if err != nil {
				return nil, err
			}
			data, err := io.ReadAll(io.LimitReader(rc, maxArchiveBytes))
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
			data, err := io.ReadAll(io.LimitReader(tr, maxArchiveBytes))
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

func installBinaryAtomically(dst string, data []byte) error {
	dir := filepath.Dir(dst)
	tmp, err := os.CreateTemp(dir, ".rorch-update-*")
	if err != nil {
		return err
	}
	tmpPath := tmp.Name()
	cleanup := true
	defer func() {
		if cleanup {
			_ = os.Remove(tmpPath)
		}
	}()
	if _, err := tmp.Write(data); err != nil {
		tmp.Close()
		return err
	}
	if err := tmp.Chmod(0o755); err != nil {
		tmp.Close()
		return err
	}
	if err := tmp.Sync(); err != nil {
		tmp.Close()
		return err
	}
	if err := tmp.Close(); err != nil {
		return err
	}

	if err := os.Rename(tmpPath, dst); err != nil {
		// On Windows, renaming over a running executable fails until the old file
		// is moved aside first.
		oldPath := dst + ".old"
		_ = os.Remove(oldPath)
		if rerr := os.Rename(dst, oldPath); rerr != nil {
			return err
		}
		if rerr := os.Rename(tmpPath, dst); rerr != nil {
			_ = os.Rename(oldPath, dst)
			return rerr
		}
		_ = os.Remove(oldPath)
	}
	cleanup = false
	return nil
}

// isNewerVersion compares semver strings like "0.3.0-dev" vs "v0.3.0" or "v0.4.0".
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
	// Release version (no prerelease suffix) is newer than a prerelease/dev build of same core version.
	return cPre != "" && lPre == ""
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
