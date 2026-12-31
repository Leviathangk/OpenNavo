package snapshot

import (
	"context"
	"testing"

	"github.com/opennavo/opennavo/server/internal/store"
	"github.com/stretchr/testify/require"
)

type putOnlyObjects struct{}

func (putOnlyObjects) Put(context.Context, string, []byte, string) error { return nil }
func (putOnlyObjects) URL(key string) string                             { return "https://cdn.example.test/" + key }

func TestSnapshotKeyFromURL(t *testing.T) {
	for _, tc := range []struct {
		url, want string
	}{
		{"https://cdn.opennavo.com/snapshots/base-v2-1-abc.json.gz", "snapshots/base-v2-1-abc.json.gz"},
		{"https://minio.example.test/opennavo-public/snapshots/text-v2-en-US-1-abc.json.gz", "snapshots/text-v2-en-US-1-abc.json.gz"},
		{"https://cdn.opennavo.com/snapshots/latest.json?v=1", "snapshots/latest.json"},
		{"https://cdn.opennavo.com/icons/a.png", ""},
		{"://bad-url", ""},
	} {
		require.Equal(t, tc.want, store.SnapshotKeyFromURL(tc.url), tc.url)
	}
}

func TestPruneRequiresPrunableObjects(t *testing.T) {
	svc := &Service{Objects: putOnlyObjects{}}
	_, err := svc.Prune(context.Background())
	require.ErrorContains(t, err, "listing and deletion")
}
