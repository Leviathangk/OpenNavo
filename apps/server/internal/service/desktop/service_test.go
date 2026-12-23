package desktop

import (
	"context"
	"crypto/ed25519"
	"crypto/rand"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"github.com/opennavo/opennavo/server/internal/store"
	"github.com/stretchr/testify/require"
	"golang.org/x/crypto/blake2b"
)

func TestManifestRequiresBothSignedUpdaterTargets(t *testing.T) {
	now := time.Date(2026, 10, 5, 0, 0, 0, 0, time.FixedZone("database-local", 8*60*60))
	artifact := func(target string, signature any) map[string]any {
		return map[string]any{"target": target, "signature": signature, "url": "https://github.com/example/opennavo/releases/download/desktop-v0.0.1/app.tar.gz", "bytes": 42, "sha256": strings.Repeat("a", 64)}
	}
	for _, tc := range []struct {
		name  string
		rows  []map[string]any
		valid bool
	}{
		{"one architecture", []map[string]any{artifact("darwin-aarch64", "public-signature")}, false},
		{"unsigned", []map[string]any{artifact("darwin-aarch64", nil), artifact("darwin-x86_64", "public-signature")}, false},
		{"duplicate target", []map[string]any{artifact("darwin-aarch64", "public-signature"), artifact("darwin-aarch64", "public-signature")}, false},
		{"both architectures", []map[string]any{artifact("darwin-aarch64", "public-signature"), artifact("darwin-x86_64", "public-signature"), artifact("dmg-universal", nil)}, true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			raw, err := json.Marshal(tc.rows)
			require.NoError(t, err)
			manifest, err := Generate(store.DesktopRelease{Version: "0.0.1", NotesEN: "English", PubDate: &now, Artifacts: raw})
			if !tc.valid {
				require.Error(t, err)
				return
			}
			require.NoError(t, err)
			require.Len(t, manifest.Platforms, 2)
			require.Equal(t, "https://github.com/example/opennavo/releases/download/desktop-v0.0.1/app.tar.gz", manifest.Platforms["darwin-aarch64"].URL)
			require.Equal(t, "English", manifest.Notes)
			require.Equal(t, time.UTC, manifest.PubDate.Location())
			encoded, err := json.Marshal(manifest)
			require.NoError(t, err)
			require.Contains(t, string(encoded), `"pub_date":"2026-10-04T16:00:00Z"`)
		})
	}
}

func TestMinisignVerificationAndHTTPSArtifacts(t *testing.T) {
	pub, priv, err := ed25519.GenerateKey(rand.Reader)
	require.NoError(t, err)
	keyID := [8]byte{0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08}
	pubRaw := append([]byte{'E', 'd'}, keyID[:]...)
	pubRaw = append(pubRaw, pub...)
	pubkeyText := "untrusted comment: minisign public key: test\n" + base64.StdEncoding.EncodeToString(pubRaw) + "\n"
	pubkeyB64 := base64.StdEncoding.EncodeToString([]byte(pubkeyText))

	payload := []byte("signed updater tarball bytes")
	digest := blake2b.Sum512(payload)
	primarySig := ed25519.Sign(priv, digest[:])
	sigPayload := append([]byte{'E', 'D'}, keyID[:]...)
	sigPayload = append(sigPayload, primarySig...)
	trustedComment := "timestamp:1700000000\tfile:OpenNavo_aarch64.app.tar.gz"
	globalSig := ed25519.Sign(priv, append(append([]byte{}, primarySig...), trustedComment...))
	sigText := strings.Join([]string{
		"untrusted comment: signature from tauri secret key",
		base64.StdEncoding.EncodeToString(sigPayload),
		"trusted comment: " + trustedComment,
		base64.StdEncoding.EncodeToString(globalSig),
	}, "\n") + "\n"
	sigB64 := base64.StdEncoding.EncodeToString([]byte(sigText))

	require.NoError(t, VerifyMinisignPayload(pubkeyB64, sigB64, "OpenNavo_aarch64.app.tar.gz", payload))
	require.Error(t, VerifyMinisignPayload(pubkeyB64, sigB64, "OpenNavo_aarch64.app.tar.gz", []byte("tampered")))
	require.Error(t, VerifyMinisignSignature(pubkeyB64, sigB64, "OpenNavo_x64.app.tar.gz"))
	require.Error(t, VerifyMinisignSignature(DefaultPinnedUpdaterPubkey, sigB64, "OpenNavo_aarch64.app.tar.gz"))

	// Tauri signs the archive inside the app bundle as OpenNavo.app.tar.gz before the build
	// renames it to the per-architecture release asset. The same canonical name is valid for
	// both updater targets, while payload signatures still reject cross-architecture bytes.
	canonicalComment := "timestamp:1700000000\tfile:OpenNavo.app.tar.gz"
	canonicalGlobal := ed25519.Sign(priv, append(append([]byte{}, primarySig...), canonicalComment...))
	canonicalSigText := strings.Join([]string{
		"untrusted comment: signature from tauri secret key",
		base64.StdEncoding.EncodeToString(sigPayload),
		"trusted comment: " + canonicalComment,
		base64.StdEncoding.EncodeToString(canonicalGlobal),
	}, "\n") + "\n"
	canonicalSigB64 := base64.StdEncoding.EncodeToString([]byte(canonicalSigText))
	require.NoError(t, VerifyMinisignPayload(pubkeyB64, canonicalSigB64, "OpenNavo_aarch64.app.tar.gz", payload))
	require.NoError(t, VerifyMinisignPayload(pubkeyB64, canonicalSigB64, "OpenNavo_x64.app.tar.gz", payload))
	require.Error(t, VerifyMinisignPayload(pubkeyB64, canonicalSigB64, "OpenNavo_x64.app.tar.gz", []byte("tampered")))
	require.Error(t, VerifyMinisignPayload(pubkeyB64, canonicalSigB64, "OpenNavo_universal.app.tar.gz", payload))

	_, err = parseMinisignPubkey(DefaultPinnedUpdaterPubkey)
	require.NoError(t, err)

	// Remote plaintext HTTP artifact URLs must be rejected.
	raw, err := json.Marshal([]map[string]any{{
		"target": "darwin-aarch64", "url": "http://cdn.example.test/OpenNavo_aarch64.app.tar.gz",
		"signature": sigB64, "bytes": 42, "sha256": strings.Repeat("a", 64),
	}})
	require.NoError(t, err)
	_, err = decodeArtifacts(raw)
	require.Error(t, err)

	// Trusted comment missing file:<name> must fail when expectedFile is required.
	noFileComment := "timestamp:1700000000"
	noFileGlobal := ed25519.Sign(priv, append(append([]byte{}, primarySig...), noFileComment...))
	noFileSigText := strings.Join([]string{
		"untrusted comment: signature from tauri secret key",
		base64.StdEncoding.EncodeToString(sigPayload),
		"trusted comment: " + noFileComment,
		base64.StdEncoding.EncodeToString(noFileGlobal),
	}, "\n") + "\n"
	noFileSigB64 := base64.StdEncoding.EncodeToString([]byte(noFileSigText))
	require.Error(t, VerifyMinisignSignature(pubkeyB64, noFileSigB64, "OpenNavo_aarch64.app.tar.gz"))
}

func TestStreamingArtifactVerifierBindsBytesSHA256AndMinisign(t *testing.T) {
	pub, priv, err := ed25519.GenerateKey(rand.Reader)
	require.NoError(t, err)
	keyID := [8]byte{0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28}
	pubRaw := append([]byte{'E', 'd'}, keyID[:]...)
	pubRaw = append(pubRaw, pub...)
	pubkeyB64 := base64.StdEncoding.EncodeToString([]byte("untrusted comment: minisign public key: test\n" + base64.StdEncoding.EncodeToString(pubRaw) + "\n"))

	signPayload := func(filename string, data []byte) string {
		digest := blake2b.Sum512(data)
		primary := ed25519.Sign(priv, digest[:])
		sigBin := append([]byte{'E', 'D'}, keyID[:]...)
		sigBin = append(sigBin, primary...)
		trusted := "timestamp:1700000000\tfile:" + filename
		global := ed25519.Sign(priv, append(append([]byte{}, primary...), trusted...))
		sigText := strings.Join([]string{
			"untrusted comment: signature from test key",
			base64.StdEncoding.EncodeToString(sigBin),
			"trusted comment: " + trusted,
			base64.StdEncoding.EncodeToString(global),
		}, "\n") + "\n"
		return base64.StdEncoding.EncodeToString([]byte(sigText))
	}

	tarball := []byte("real-signed-updater-archive-payload")
	tampered := []byte("evil-signed-updater-archive-payload")
	dmg := []byte("real-universal-dmg-payload")
	tarSum := sha256.Sum256(tarball)
	dmgSum := sha256.Sum256(dmg)
	sig := signPayload("OpenNavo_aarch64.app.tar.gz", tarball)

	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/OpenNavo_aarch64.app.tar.gz":
			_, _ = w.Write(tarball)
		case "/tampered/OpenNavo_aarch64.app.tar.gz":
			_, _ = w.Write(tampered)
		case "/OpenNavo_1.2.3_universal.dmg":
			_, _ = w.Write(dmg)
		default:
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(srv.Close)

	verify := NewReleaseArtifactVerifier("", srv.Client())
	ctx := context.Background()

	// Valid updater tarball passes bytes + sha256 + Ed25519 minisign digest verification.
	require.NoError(t, verify(ctx, "1.2.3", Artifact{
		Target:    "darwin-aarch64",
		URL:       srv.URL + "/OpenNavo_aarch64.app.tar.gz",
		Signature: &sig,
		Bytes:     int64(len(tarball)),
		SHA256:    hex.EncodeToString(tarSum[:]),
	}, pubkeyB64))

	// Valid universal DMG passes bytes + sha256 verification.
	require.NoError(t, verify(ctx, "1.2.3", Artifact{
		Target: "dmg-universal",
		URL:    srv.URL + "/OpenNavo_1.2.3_universal.dmg",
		Bytes:  int64(len(dmg)),
		SHA256: hex.EncodeToString(dmgSum[:]),
	}, pubkeyB64))

	// Tampered archive bytes fail even if sha256 matches the tampered payload (minisign catches it).
	tamperedSum := sha256.Sum256(tampered)
	err = verify(ctx, "1.2.3", Artifact{
		Target:    "darwin-aarch64",
		URL:       srv.URL + "/tampered/OpenNavo_aarch64.app.tar.gz",
		Signature: &sig,
		Bytes:     int64(len(tampered)),
		SHA256:    hex.EncodeToString(tamperedSum[:]),
	}, pubkeyB64)
	require.ErrorIs(t, err, ErrArtifactInvalid)

	// Spoofed sha256 metadata fails.
	err = verify(ctx, "1.2.3", Artifact{
		Target:    "darwin-aarch64",
		URL:       srv.URL + "/OpenNavo_aarch64.app.tar.gz",
		Signature: &sig,
		Bytes:     int64(len(tarball)),
		SHA256:    strings.Repeat("0", 64),
	}, pubkeyB64)
	require.ErrorIs(t, err, ErrArtifactInvalid)

	// Spoofed byte length fails.
	err = verify(ctx, "1.2.3", Artifact{
		Target:    "darwin-aarch64",
		URL:       srv.URL + "/OpenNavo_aarch64.app.tar.gz",
		Signature: &sig,
		Bytes:     int64(len(tarball)) + 1,
		SHA256:    hex.EncodeToString(tarSum[:]),
	}, pubkeyB64)
	require.ErrorIs(t, err, ErrArtifactInvalid)

	// Missing release asset fails.
	err = verify(ctx, "1.2.3", Artifact{
		Target:    "darwin-aarch64",
		URL:       srv.URL + "/missing/OpenNavo_aarch64.app.tar.gz",
		Signature: &sig,
		Bytes:     int64(len(tarball)),
		SHA256:    hex.EncodeToString(tarSum[:]),
	}, pubkeyB64)
	require.ErrorIs(t, err, ErrArtifactInvalid)

	// Pinned repository rejects third-party URLs before making any request.
	pinnedVerify := NewReleaseArtifactVerifier("opennavo/OpenNavo", srv.Client())
	err = pinnedVerify(ctx, "1.2.3", Artifact{
		Target:    "darwin-aarch64",
		URL:       srv.URL + "/OpenNavo_aarch64.app.tar.gz",
		Signature: &sig,
		Bytes:     int64(len(tarball)),
		SHA256:    hex.EncodeToString(tarSum[:]),
	}, pubkeyB64)
	require.ErrorIs(t, err, ErrArtifactInvalid)
	require.True(t, isGitHubArtifactHost("github.com"))
	require.True(t, isGitHubArtifactHost("release-assets.githubusercontent.com"))
	require.False(t, isGitHubArtifactHost("evil-githubusercontent.com"))
}
