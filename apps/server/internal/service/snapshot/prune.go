package snapshot

import (
	"context"
	"errors"
	"fmt"
	"strings"
	"time"

	"github.com/opennavo/opennavo/server/internal/storage"
)

const (
	// DefaultRetentionAge keeps recently published snapshot objects addressable for
	// in-flight desktop downloads and edge caches after a newer build supersedes them.
	DefaultRetentionAge = 6 * time.Hour
	// DefaultKeepSnapshots protects the most recent valid v2 bundles regardless of age,
	// ensuring a paused worker never loses the active snapshot or rollback baseline.
	DefaultKeepSnapshots = 3
)

type PruneResult struct {
	ObjectsDeleted int64
	RecordsDeleted int64
	Skipped        bool
}

type prunableObjects interface {
	ListObjects(context.Context, string) ([]storage.ObjectInfo, error)
	Delete(context.Context, string) error
}

// Prune removes expired snapshot objects and metadata while always preserving
// snapshots/latest.json, the most recent v2 bundles, and anything within the
// retention grace window. Pending privacy revocations are skipped so Build owns
// immediate full revocation without interference.
func (s *Service) Prune(ctx context.Context) (PruneResult, error) {
	objects, ok := s.Objects.(prunableObjects)
	if !ok {
		return PruneResult{}, errors.New("snapshot pruning requires object listing and deletion")
	}
	var result PruneResult
	err := s.Store.WithBlockingAdvisoryLock(ctx, "snapshot:build", func(ctx context.Context) error {
		visibility, err := s.Store.SnapshotVisibility(ctx)
		if err != nil {
			return err
		}
		if visibility.RevocationGeneration > visibility.SnapshotRevocation {
			result.Skipped = true
			return nil
		}
		cutoff := s.now().Add(-DefaultRetentionAge)
		plan, err := s.Store.SnapshotRetentionPlan(ctx, cutoff, DefaultKeepSnapshots)
		if err != nil {
			return err
		}
		if !plan.HasActiveV2 {
			result.Skipped = true
			return nil
		}
		listed, err := objects.ListObjects(ctx, "snapshots/")
		if err != nil {
			return err
		}
		for _, item := range listed {
			if plan.KeepKeys[item.Key] {
				continue
			}
			if !strings.HasPrefix(item.Key, "snapshots/") || !strings.HasSuffix(item.Key, ".json.gz") {
				continue
			}
			if !item.Modified.IsZero() && !item.Modified.Before(cutoff) {
				continue
			}
			if err := objects.Delete(ctx, item.Key); err != nil {
				return fmt.Errorf("prune snapshot object: %w", err)
			}
			result.ObjectsDeleted++
		}
		recordsDeleted, err := s.Store.PruneSnapshots(ctx, plan.KeepIDs, plan.KeepSHA256s)
		if err != nil {
			return err
		}
		result.RecordsDeleted = recordsDeleted
		return nil
	})
	return result, err
}
