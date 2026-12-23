package desktoppublish

import (
	"crypto/ed25519"
	"crypto/rand"
	"encoding/base64"
	"encoding/json"
	"strings"
	"testing"

	"golang.org/x/crypto/blake2b"
)

func testMinisignFixture(t *testing.T) (pubkeyB64 string, sign func(filename string) string) {
	t.Helper()
	pub, priv, err := ed25519.GenerateKey(rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	keyID := [8]byte{0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88}
	pubRaw := append([]byte{'E', 'd'}, keyID[:]...)
	pubRaw = append(pubRaw, pub...)
	pubkeyText := "untrusted comment: minisign public key: test\n" + base64.StdEncoding.EncodeToString(pubRaw) + "\n"
	pubkeyB64 = base64.StdEncoding.EncodeToString([]byte(pubkeyText))
	sign = func(filename string) string {
		digest := blake2b.Sum512([]byte("artifact:" + filename))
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
	return pubkeyB64, sign
}

func TestValidateArtifactsPinsVersionRepositoryTargetsAndMinisign(t *testing.T) {
	pubkey, sign := testMinisignFixture(t)
	build := func() []map[string]any {
		rows := []map[string]any{}
		for target, name := range map[string]string{
			"darwin-aarch64": "OpenNavo_aarch64.app.tar.gz",
			"darwin-x86_64":  "OpenNavo_x64.app.tar.gz",
			"dmg-universal":  "OpenNavo_1.2.3_universal.dmg",
		} {
			var sig any
			if target != "dmg-universal" {
				sig = sign(name)
			}
			rows = append(rows, map[string]any{
				"target":    target,
				"url":       "https://github.com/opennavo/OpenNavo/releases/download/desktop-v1.2.3/" + name,
				"signature": sig,
				"bytes":     1024,
				"sha256":    strings.Repeat("a", 64),
			})
		}
		return rows
	}

	raw, _ := json.Marshal(build())
	if _, err := validateArtifacts("opennavo/OpenNavo", "1.2.3", raw, pubkey); err != nil {
		t.Fatal(err)
	}

	canonical := build()
	for i := range canonical {
		if canonical[i]["target"] != "dmg-universal" {
			canonical[i]["signature"] = sign("OpenNavo.app.tar.gz")
		}
	}
	raw, _ = json.Marshal(canonical)
	if _, err := validateArtifacts("opennavo/OpenNavo", "1.2.3", raw, pubkey); err != nil {
		t.Fatalf("canonical Tauri signed archive name was rejected: %v", err)
	}
	if _, err := validateArtifacts("opennavo/OpenNavo", "1.2.4", raw, pubkey); err == nil {
		t.Fatal("accepted wrong version")
	}
	if _, err := validateArtifacts("opennavo/OpenNavo", "1.2.3", raw, "invalid-pubkey"); err == nil {
		t.Fatal("accepted signature against wrong public key")
	}

	tampered := build()
	tampered[0]["url"] = "https://example.com/untrusted.dmg"
	raw, _ = json.Marshal(tampered)
	if _, err := validateArtifacts("opennavo/OpenNavo", "1.2.3", raw, pubkey); err == nil {
		t.Fatal("accepted third-party artifact")
	}

	badSig := build()
	for i := range badSig {
		if badSig[i]["target"] == "darwin-aarch64" {
			badSig[i]["signature"] = sign("OpenNavo_x64.app.tar.gz")
		}
	}
	raw, _ = json.Marshal(badSig)
	if _, err := validateArtifacts("opennavo/OpenNavo", "1.2.3", raw, pubkey); err == nil {
		t.Fatal("accepted mismatched target signature")
	}

	dup := build()
	dup[0] = dup[1]
	raw, _ = json.Marshal(dup)
	if _, err := validateArtifacts("opennavo/OpenNavo", "1.2.3", raw, pubkey); err == nil {
		t.Fatal("accepted duplicate target")
	}
}
