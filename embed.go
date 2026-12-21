package scarf

import (
	"bytes"
	"compress/gzip"
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"runtime"
	"strings"
)

func resolveLibraryPath(opts LoadOptions) (string, error) {
	if opts.Path != "" {
		return opts.Path, nil
	}
	if opts.EnvVar != "" {
		if v := os.Getenv(opts.EnvVar); v != "" {
			return v, nil
		}
	}
	if opts.Name == "" {
		return "", fmt.Errorf("scarf: either LoadOptions.Path or LoadOptions.Name must be set")
	}
	filename := PlatformLibFilename(opts.Name)
	var tried []string

	check := func(candidate string) (string, bool) {
		tried = append(tried, candidate)
		info, err := os.Stat(candidate)
		if err != nil || info.IsDir() {
			return candidate, false
		}
		// Always return an absolute path for filesystem matches so dlopen never
		// treats a relative match (such as WithSearchDirs(".")) as a bare soname.
		if abs, absErr := filepath.Abs(candidate); absErr == nil {
			return abs, true
		}
		return candidate, true
	}

	for _, dir := range opts.SearchDirs {
		if p, ok := check(filepath.Join(dir, filename)); ok {
			return p, nil
		}
	}

	if exe, err := os.Executable(); err == nil {
		exeDir := filepath.Dir(exe)
		if p, ok := check(filepath.Join(exeDir, filename)); ok {
			return p, nil
		}
		switch runtime.GOOS {
		case "darwin":
			if p, ok := check(filepath.Join(exeDir, "..", "Frameworks", filename)); ok {
				return p, nil
			}
		case "ios":
			if p, ok := check(filepath.Join(exeDir, "Frameworks", filename)); ok {
				return p, nil
			}
		}
	}

	if len(opts.Embedded) > 0 {
		return extractEmbeddedLib(opts.Embedded, opts.CacheDir)
	}

	return "", fmt.Errorf("scarf: library %q not found (tried: %s)", filename, strings.Join(tried, ", "))
}

func missingLibraryHint(opts LoadOptions) string {
	platform := runtime.GOOS + "/" + runtime.GOARCH
	if opts.EnvVar != "" {
		return fmt.Sprintf(
			"no embedded binary for %s: use a release tag (vX.Y.Z), set %s or scarf.WithPath, or build one with `scarf bundle`",
			platform, opts.EnvVar,
		)
	}
	return fmt.Sprintf(
		"no embedded binary for %s: use a release tag (vX.Y.Z), pass scarf.WithPath, or build one with `scarf bundle`",
		platform,
	)
}

func isGzipData(data []byte) bool {
	return len(data) >= 2 && data[0] == 0x1f && data[1] == 0x8b
}

func extractEmbeddedLib(data []byte, cacheDir string) (string, error) {
	p, err := extractEmbeddedToDisk(data, cacheDir)
	if err == nil {
		return p, nil
	}
	// On read-only Linux containers where cacheDir/temp is unwritable, fall
	// back to an in-memory memfd_create descriptor loaded via /proc/self/fd.
	if memPath, memErr := extractEmbeddedMemfd(data); memErr == nil {
		return memPath, nil
	}
	return "", err
}

func extractEmbeddedToDisk(data []byte, cacheDir string) (string, error) {
	sum := sha256.Sum256(data)
	hexSum := hex.EncodeToString(sum[:])
	gzipped := isGzipData(data)

	baseDir := cacheDir
	if baseDir == "" {
		var err error
		baseDir, err = os.UserCacheDir()
		if err != nil {
			baseDir = os.TempDir()
		}
		baseDir = filepath.Join(baseDir, "scarf")
	}
	targetDir := filepath.Join(baseDir, hexSum[:16])
	if err := os.MkdirAll(targetDir, 0o755); err != nil {
		return "", fmt.Errorf("scarf: create cache dir %q: %w", targetDir, err)
	}
	// Content-addressed filename ensures multiple packages sharing one bundled
	// embedded library extract once and reuse the same dlopen handle.
	filename := PlatformLibFilename("scarf")
	targetPath := filepath.Join(targetDir, filename)
	digestPath := targetPath + ".sha256"

	if gzipped {
		if rawDigest, err := os.ReadFile(digestPath); err == nil {
			if verifyFileSHA256(targetPath, strings.TrimSpace(string(rawDigest))) == nil {
				return targetPath, nil
			}
		}
	} else if err := verifyFileSHA256(targetPath, hexSum); err == nil {
		return targetPath, nil
	}

	tmp, err := os.CreateTemp(targetDir, filename+".tmp-*")
	if err != nil {
		return "", fmt.Errorf("scarf: create temp lib: %w", err)
	}
	tmpPath := tmp.Name()
	cleanupTmp := true
	defer func() {
		if cleanupTmp {
			_ = os.Remove(tmpPath)
		}
	}()

	rawHex := hexSum
	if gzipped {
		gz, err := gzip.NewReader(bytes.NewReader(data))
		if err != nil {
			_ = tmp.Close()
			return "", fmt.Errorf("scarf: decompress embedded lib: %w", err)
		}
		h := sha256.New()
		if _, err := io.Copy(io.MultiWriter(tmp, h), gz); err != nil {
			_ = gz.Close()
			_ = tmp.Close()
			return "", fmt.Errorf("scarf: decompress embedded lib: %w", err)
		}
		if err := gz.Close(); err != nil {
			_ = tmp.Close()
			return "", fmt.Errorf("scarf: decompress embedded lib: %w", err)
		}
		rawHex = hex.EncodeToString(h.Sum(nil))
	} else {
		if _, err := tmp.Write(data); err != nil {
			_ = tmp.Close()
			return "", fmt.Errorf("scarf: write temp lib: %w", err)
		}
	}
	if err := tmp.Chmod(0o755); err != nil {
		_ = tmp.Close()
		return "", fmt.Errorf("scarf: chmod temp lib: %w", err)
	}
	if err := tmp.Close(); err != nil {
		return "", fmt.Errorf("scarf: close temp lib: %w", err)
	}
	if err := os.Rename(tmpPath, targetPath); err != nil {
		// Another process may have extracted (or loaded on Windows) the exact
		// same content concurrently. Reuse it only if its digest matches.
		if verifyFileSHA256(targetPath, rawHex) == nil {
			return targetPath, nil
		}
		return "", fmt.Errorf("scarf: install cached lib: %w", err)
	}
	cleanupTmp = false
	if gzipped {
		// Persist uncompressed SHA-256 atomically so subsequent cache hits
		// detect truncated or corrupted cached libraries.
		if dTmp, err := os.CreateTemp(targetDir, filename+".sha256.tmp-*"); err == nil {
			dPath := dTmp.Name()
			if _, wErr := dTmp.WriteString(rawHex + "\n"); wErr == nil && dTmp.Close() == nil {
				if os.Rename(dPath, digestPath) != nil {
					_ = os.Remove(dPath)
				}
			} else {
				_ = dTmp.Close()
				_ = os.Remove(dPath)
			}
		}
	}
	return targetPath, nil
}

func verifyFileSHA256(path, wantHex string) error {
	f, err := os.Open(path)
	if err != nil {
		return err
	}
	defer func() { _ = f.Close() }()
	h := sha256.New()
	if _, err := io.Copy(h, f); err != nil {
		return err
	}
	got := hex.EncodeToString(h.Sum(nil))
	if !strings.EqualFold(got, strings.TrimSpace(wantHex)) {
		return fmt.Errorf("scarf: sha256 mismatch for %q: got %s, want %s", path, got, wantHex)
	}
	return nil
}
