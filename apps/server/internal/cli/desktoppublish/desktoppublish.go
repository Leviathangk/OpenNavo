// desktop-publish promotes a verified GitHub release using production-local credentials.
package desktoppublish

import (
	"context"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"os"
	"regexp"
	"strings"
	"time"

	"github.com/opennavo/opennavo/server/internal/config"
	"github.com/opennavo/opennavo/server/internal/service/assets"
	"github.com/opennavo/opennavo/server/internal/service/desktop"
	"github.com/opennavo/opennavo/server/internal/storage"
	"github.com/opennavo/opennavo/server/internal/store"
)

var sha256Hex = regexp.MustCompile(`^[0-9a-fA-F]{64}$`)

func validateArtifacts(repo, version string, raw []byte, pubkey string) ([]desktop.Artifact, error) {
	var artifacts []struct {
		Target    string  `json:"target"`
		URL       string  `json:"url"`
		Signature *string `json:"signature"`
		Bytes     int64   `json:"bytes"`
		SHA256    string  `json:"sha256"`
	}
	if err := json.Unmarshal(raw, &artifacts); err != nil {
		return nil, err
	}
	trimmedRepo := strings.TrimSpace(repo)
	if trimmedRepo == "" {
		trimmedRepo = "opennavo/OpenNavo"
	}
	expected := map[string]string{"darwin-aarch64": "OpenNavo_aarch64.app.tar.gz", "darwin-x86_64": "OpenNavo_x64.app.tar.gz", "dmg-universal": "OpenNavo_" + version + "_universal.dmg"}
	if len(artifacts) != len(expected) {
		return nil, errors.New("release must contain all three artifacts")
	}
	out := make([]desktop.Artifact, 0, len(artifacts))
	for _, artifact := range artifacts {
		name, ok := expected[artifact.Target]
		if !ok || artifact.URL != "https://github.com/"+trimmedRepo+"/releases/download/desktop-v"+version+"/"+name {
			return nil, errors.New("release artifacts must belong to the selected GitHub version")
		}
		if artifact.Bytes <= 0 || !sha256Hex.MatchString(artifact.SHA256) {
			return nil, errors.New("release artifacts must carry valid size and sha256")
		}
		if artifact.Target != "dmg-universal" {
			if artifact.Signature == nil || strings.TrimSpace(*artifact.Signature) == "" {
				return nil, errors.New("updater artifact is missing signature")
			}
			if err := desktop.VerifyMinisignSignature(pubkey, *artifact.Signature, name); err != nil {
				return nil, fmt.Errorf("updater artifact signature invalid for %s: %w", artifact.Target, err)
			}
		}
		out = append(out, desktop.Artifact{
			Target:    artifact.Target,
			URL:       artifact.URL,
			Signature: artifact.Signature,
			Bytes:     artifact.Bytes,
			SHA256:    artifact.SHA256,
		})
		delete(expected, artifact.Target)
	}
	return out, nil
}

func run(ctx context.Context, version string, apply bool) error {
	if !regexp.MustCompile(`^\d+\.\d+\.\d+(-[0-9A-Za-z.]+)?$`).MatchString(version) {
		return errors.New("invalid version")
	}
	cfg, err := config.Load()
	if err != nil {
		return errors.New("production configuration is invalid")
	}
	st, err := store.Open(ctx, cfg)
	if err != nil {
		return errors.New("cannot open production store")
	}
	defer func() { _ = st.Close() }()
	channel := "stable"
	if strings.Contains(version, "-") {
		channel = "beta"
	}
	var row store.DesktopRelease
	if err := st.DB.WithContext(ctx).Where("version = ? AND channel = ?", version, channel).First(&row).Error; err != nil {
		return errors.New("release draft not found")
	}
	pubkey := strings.TrimSpace(cfg.DesktopUpdaterPubkey)
	if pubkey == "" {
		pubkey = desktop.DefaultPinnedUpdaterPubkey
	}
	repo := strings.TrimSpace(cfg.DesktopReleaseRepository)
	if repo == "" {
		repo = "opennavo/OpenNavo"
	}
	artifacts, err := validateArtifacts(repo, version, row.Artifacts, pubkey)
	if err != nil {
		return err
	}
	var verifier func(context.Context, string, desktop.Artifact, string) error
	if cfg.ShouldVerifyDesktopArtifacts() {
		verifier = desktop.NewReleaseArtifactVerifier(repo, nil)
	}
	if !apply {
		if verifier != nil {
			for _, artifact := range artifacts {
				if err := verifier(ctx, version, artifact, pubkey); err != nil {
					return fmt.Errorf("artifact verification failed for %s: %w", artifact.Target, err)
				}
			}
		}
		fmt.Printf("Ready to publish %s (%s)\n", version, channel)
		return nil
	}
	client, err := storage.New(cfg)
	if err != nil {
		return errors.New("cannot initialize manifest storage")
	}
	svc := &desktop.Service{
		Store:            st,
		Objects:          desktop.S3Objects{S3Objects: assets.S3Objects{Client: client}},
		UpdaterPublicKey: pubkey,
		VerifyArtifact:   verifier,
	}
	if _, err := svc.Mutate(ctx, "PublishDesktopRelease", row.ID, nil, store.AuditActor{UserAgent: "OpenNavo GitHub release promotion"}); err != nil {
		return errors.New("release promotion failed; inspect production audit privately")
	}
	fmt.Printf("Published desktop %s (%s)\n", version, channel)
	return nil
}

func Main() {
	version := flag.String("version", "", "Registered GitHub release version")
	apply := flag.Bool("apply", false, "Publish the update manifest")
	flag.Parse()
	ctx, cancel := context.WithTimeout(context.Background(), 4*time.Minute)
	err := run(ctx, *version, *apply)
	cancel()
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}
