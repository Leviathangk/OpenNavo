package desktop

import (
	"bytes"
	"crypto/ed25519"
	"encoding/base64"
	"errors"
	"strings"

	"golang.org/x/crypto/blake2b"
)

// DefaultPinnedUpdaterPubkey matches apps/desktop/src-tauri/tauri.conf.json plugins.updater.pubkey.
const DefaultPinnedUpdaterPubkey = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDU1MjBGMTM4Q0Q5ODdDNkUKUldSdWZKak5PUEVnVmZnQ2lzN0ZKUXVpdThIWFlpUEdidmdxSC9vekNCOElpMElURmVZSEFFTDMK"

type minisignPubkey struct {
	keyID [8]byte
	pub   ed25519.PublicKey
}

type minisignSignature struct {
	alg            [2]byte
	keyID          [8]byte
	sig            []byte
	trustedComment string
	globalSig      []byte
}

func decodeMaybeWrappedBase64(input string) (string, error) {
	trimmed := strings.TrimSpace(input)
	if trimmed == "" {
		return "", errors.New("empty minisign block")
	}
	if strings.Contains(trimmed, "\n") {
		return trimmed, nil
	}
	decoded, err := base64.StdEncoding.DecodeString(trimmed)
	if err != nil {
		return "", err
	}
	return string(decoded), nil
}

func parseMinisignPubkey(raw string) (minisignPubkey, error) {
	text, err := decodeMaybeWrappedBase64(raw)
	if err != nil {
		return minisignPubkey{}, err
	}
	lines := splitNonEmptyLines(text)
	if len(lines) != 2 || !strings.HasPrefix(lines[0], "untrusted comment:") {
		return minisignPubkey{}, errors.New("invalid minisign public key format")
	}
	bin, err := base64.StdEncoding.DecodeString(lines[1])
	if err != nil || len(bin) != 42 || bin[0] != 'E' || bin[1] != 'd' {
		return minisignPubkey{}, errors.New("invalid minisign public key payload")
	}
	var out minisignPubkey
	copy(out.keyID[:], bin[2:10])
	out.pub = ed25519.PublicKey(bin[10:42])
	return out, nil
}

func parseMinisignSignature(raw string) (minisignSignature, error) {
	text, err := decodeMaybeWrappedBase64(raw)
	if err != nil {
		return minisignSignature{}, err
	}
	lines := splitNonEmptyLines(text)
	if len(lines) != 4 || !strings.HasPrefix(lines[0], "untrusted comment:") || !strings.HasPrefix(lines[2], "trusted comment:") {
		return minisignSignature{}, errors.New("invalid minisign signature format")
	}
	sigBin, err := base64.StdEncoding.DecodeString(lines[1])
	if err != nil || len(sigBin) != 74 {
		return minisignSignature{}, errors.New("invalid minisign signature payload")
	}
	globalSig, err := base64.StdEncoding.DecodeString(lines[3])
	if err != nil || len(globalSig) != ed25519.SignatureSize {
		return minisignSignature{}, errors.New("invalid minisign global signature")
	}
	var out minisignSignature
	copy(out.alg[:], sigBin[0:2])
	if out.alg != [2]byte{'E', 'd'} && out.alg != [2]byte{'E', 'D'} {
		return minisignSignature{}, errors.New("unsupported minisign algorithm")
	}
	copy(out.keyID[:], sigBin[2:10])
	out.sig = sigBin[10:74]
	out.trustedComment = strings.TrimPrefix(lines[2], "trusted comment:")
	out.trustedComment = strings.TrimPrefix(out.trustedComment, " ")
	out.globalSig = globalSig
	return out, nil
}

func splitNonEmptyLines(text string) []string {
	raw := strings.Split(strings.ReplaceAll(text, "\r\n", "\n"), "\n")
	out := make([]string, 0, len(raw))
	for _, line := range raw {
		if trimmed := strings.TrimSpace(line); trimmed != "" {
			out = append(out, trimmed)
		}
	}
	return out
}

const tauriSignedUpdaterArchive = "OpenNavo.app.tar.gz"

func trustedCommentFileMatches(name, expectedFile string) bool {
	if name == expectedFile {
		return true
	}
	return name == tauriSignedUpdaterArchive && (expectedFile == "OpenNavo_aarch64.app.tar.gz" || expectedFile == "OpenNavo_x64.app.tar.gz")
}

func verifyMinisignParsed(pubkeyRaw, sigRaw, expectedFile string) (minisignPubkey, minisignSignature, error) {
	pub, err := parseMinisignPubkey(pubkeyRaw)
	if err != nil {
		return minisignPubkey{}, minisignSignature{}, err
	}
	sig, err := parseMinisignSignature(sigRaw)
	if err != nil {
		return minisignPubkey{}, minisignSignature{}, err
	}
	if !bytes.Equal(pub.keyID[:], sig.keyID[:]) {
		return minisignPubkey{}, minisignSignature{}, errors.New("minisign key id mismatch")
	}
	globalMsg := make([]byte, 0, len(sig.sig)+len(sig.trustedComment))
	globalMsg = append(globalMsg, sig.sig...)
	globalMsg = append(globalMsg, sig.trustedComment...)
	if !ed25519.Verify(pub.pub, globalMsg, sig.globalSig) {
		return minisignPubkey{}, minisignSignature{}, errors.New("minisign global signature verification failed")
	}
	if expectedFile != "" {
		foundFile := false
		for _, field := range strings.Fields(sig.trustedComment) {
			if name, ok := strings.CutPrefix(field, "file:"); ok {
				if !trustedCommentFileMatches(name, expectedFile) {
					return minisignPubkey{}, minisignSignature{}, errors.New("minisign trusted comment file mismatch")
				}
				foundFile = true
			}
		}
		if !foundFile {
			return minisignPubkey{}, minisignSignature{}, errors.New("minisign trusted comment missing file")
		}
	}
	return pub, sig, nil
}

// VerifyMinisignSignature verifies that a minisign signature matches the pinned public key ID,
// carries a cryptographically valid Ed25519 global signature over (sig || trusted_comment), and
// (when expectedFile is provided) binds that exact filename in the trusted comment.
func VerifyMinisignSignature(pubkeyRaw, sigRaw, expectedFile string) error {
	_, _, err := verifyMinisignParsed(pubkeyRaw, sigRaw, expectedFile)
	return err
}

// VerifyMinisignDigest verifies a prehashed ("ED") minisign signature against a streamed
// BLAKE2b-512 digest of the artifact payload, allowing O(1)-memory verification of large archives.
func VerifyMinisignDigest(pubkeyRaw, sigRaw, expectedFile string, blake2b512 [64]byte) error {
	pub, sig, err := verifyMinisignParsed(pubkeyRaw, sigRaw, expectedFile)
	if err != nil {
		return err
	}
	if sig.alg != [2]byte{'E', 'D'} {
		return errors.New("minisign signature must use prehashed ED algorithm")
	}
	if !ed25519.Verify(pub.pub, blake2b512[:], sig.sig) {
		return errors.New("minisign payload signature verification failed")
	}
	return nil
}

// VerifyMinisignPayload verifies both the primary minisign signature over payload and the global
// signature over the trusted comment.
func VerifyMinisignPayload(pubkeyRaw, sigRaw, expectedFile string, payload []byte) error {
	pub, sig, err := verifyMinisignParsed(pubkeyRaw, sigRaw, expectedFile)
	if err != nil {
		return err
	}
	msg := payload
	if sig.alg == [2]byte{'E', 'D'} {
		sum := blake2b.Sum512(payload)
		msg = sum[:]
	}
	if !ed25519.Verify(pub.pub, msg, sig.sig) {
		return errors.New("minisign payload signature verification failed")
	}
	return nil
}
