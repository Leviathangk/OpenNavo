package desktop

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"path"
	"strings"
	"time"

	"github.com/opennavo/opennavo/server/internal/fetch"
	"golang.org/x/crypto/blake2b"
)

// MaxReleaseArtifactBytes bounds the maximum size streamed during release artifact verification.
const MaxReleaseArtifactBytes int64 = 512 << 20

// ErrArtifactInvalid marks deterministic release artifact validation/cryptographic mismatches
// (as opposed to transient upstream network errors).
var ErrArtifactInvalid = errors.New("desktop artifact invalid")

// ExpectedArtifactFilename returns the canonical GitHub release filename for a desktop target.
func ExpectedArtifactFilename(version, target string) (string, bool) {
	switch target {
	case "darwin-aarch64":
		return "OpenNavo_aarch64.app.tar.gz", true
	case "darwin-x86_64":
		return "OpenNavo_x64.app.tar.gz", true
	case "dmg-universal":
		if strings.TrimSpace(version) == "" {
			return "", false
		}
		return "OpenNavo_" + strings.TrimSpace(version) + "_universal.dmg", true
	default:
		return "", false
	}
}

// ValidateReleaseArtifactURL enforces the expected GitHub release asset URL when repo is configured,
// returning the expected filename bound into the minisign trusted comment.
func ValidateReleaseArtifactURL(repo, version string, artifact Artifact) (string, error) {
	trimmedRepo := strings.TrimSpace(repo)
	if trimmedRepo != "" {
		expectedName, ok := ExpectedArtifactFilename(version, artifact.Target)
		if !ok {
			return "", fmt.Errorf("%w: unsupported target %q", ErrArtifactInvalid, artifact.Target)
		}
		expectedURL := "https://github.com/" + trimmedRepo + "/releases/download/desktop-v" + strings.TrimSpace(version) + "/" + expectedName
		if artifact.URL != expectedURL {
			return "", fmt.Errorf("%w: artifact URL does not match release %s/%s", ErrArtifactInvalid, trimmedRepo, version)
		}
		return expectedName, nil
	}
	u, err := url.Parse(artifact.URL)
	if err != nil || u.Hostname() == "" || u.User != nil {
		return "", fmt.Errorf("%w: invalid artifact URL", ErrArtifactInvalid)
	}
	return path.Base(u.Path), nil
}

func isGitHubArtifactHost(host string) bool {
	h := strings.ToLower(strings.TrimSuffix(strings.TrimSpace(host), "."))
	return h == "github.com" || strings.HasSuffix(h, ".githubusercontent.com")
}

// NewReleaseArtifactVerifier builds an SSRF-hardened streaming verifier that downloads each release
// artifact, validates its exact byte size and SHA-256 digest, and verifies the Ed25519 minisign
// payload signature over the streamed BLAKE2b-512 digest against the pinned updater public key.
func NewReleaseArtifactVerifier(repo string, client *http.Client) func(ctx context.Context, version string, artifact Artifact, pubkey string) error {
	trimmedRepo := strings.TrimSpace(repo)
	if client == nil {
		c := fetch.NewClient(3 * time.Minute)
		baseRedirect := c.CheckRedirect
		c.CheckRedirect = func(req *http.Request, via []*http.Request) error {
			if err := baseRedirect(req, via); err != nil {
				return err
			}
			if req.URL.Scheme != "https" {
				return errors.New("artifact redirect must use https")
			}
			if trimmedRepo != "" && !isGitHubArtifactHost(req.URL.Hostname()) {
				return errors.New("artifact redirect escaped GitHub release hosts")
			}
			return nil
		}
		client = c
	}
	return func(ctx context.Context, version string, artifact Artifact, pubkey string) error {
		expectedFile, err := ValidateReleaseArtifactURL(trimmedRepo, version, artifact)
		if err != nil {
			return err
		}
		if artifact.Bytes <= 0 || artifact.Bytes > MaxReleaseArtifactBytes {
			return fmt.Errorf("%w: artifact size out of bounds", ErrArtifactInvalid)
		}
		needsSignature := artifact.Target != "dmg-universal" && strings.TrimSpace(pubkey) != ""
		if needsSignature {
			if artifact.Signature == nil || strings.TrimSpace(*artifact.Signature) == "" {
				return fmt.Errorf("%w: missing updater signature", ErrArtifactInvalid)
			}
			// Fail fast on wrong key ID, bad global signature, or wrong filename before downloading bytes.
			if err := VerifyMinisignSignature(pubkey, *artifact.Signature, expectedFile); err != nil {
				return fmt.Errorf("%w: %w", ErrArtifactInvalid, err)
			}
		}
		req, err := http.NewRequestWithContext(ctx, http.MethodGet, artifact.URL, nil)
		if err != nil {
			return fmt.Errorf("%w: %w", ErrArtifactInvalid, err)
		}
		req.Header.Set("User-Agent", "OpenNavo-ReleaseVerifier/1.0")
		resp, err := client.Do(req) // #nosec G704 -- URL is pinned to GitHub release asset and client enforces public-IP DNS + redirect allowlist.
		if err != nil {
			return err
		}
		defer func() { _ = resp.Body.Close() }()
		if resp.StatusCode == http.StatusNotFound || resp.StatusCode == http.StatusGone || resp.StatusCode == http.StatusForbidden {
			return fmt.Errorf("%w: release artifact unavailable (HTTP %d)", ErrArtifactInvalid, resp.StatusCode)
		}
		if resp.StatusCode != http.StatusOK {
			return fmt.Errorf("unexpected artifact HTTP status %d", resp.StatusCode)
		}
		if resp.ContentLength > 0 && resp.ContentLength != artifact.Bytes {
			return fmt.Errorf("%w: artifact content-length mismatch", ErrArtifactInvalid)
		}
		shaHasher := sha256.New()
		b2Hasher, err := blake2b.New512(nil)
		if err != nil {
			return err
		}
		written, err := io.Copy(io.MultiWriter(shaHasher, b2Hasher), io.LimitReader(resp.Body, artifact.Bytes+1))
		if err != nil {
			return err
		}
		if written != artifact.Bytes {
			return fmt.Errorf("%w: artifact byte count mismatch", ErrArtifactInvalid)
		}
		if !strings.EqualFold(hex.EncodeToString(shaHasher.Sum(nil)), artifact.SHA256) {
			return fmt.Errorf("%w: artifact sha256 mismatch", ErrArtifactInvalid)
		}
		if needsSignature {
			var blakeDigest [64]byte
			copy(blakeDigest[:], b2Hasher.Sum(nil))
			if err := VerifyMinisignDigest(pubkey, *artifact.Signature, expectedFile, blakeDigest); err != nil {
				return fmt.Errorf("%w: %w", ErrArtifactInvalid, err)
			}
		}
		return nil
	}
}
