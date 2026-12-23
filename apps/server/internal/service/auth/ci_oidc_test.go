package auth

import (
	"context"
	"crypto/rand"
	"crypto/rsa"
	"encoding/base64"
	"encoding/json"
	"math/big"
	"net/http"
	"net/http/httptest"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/golang-jwt/jwt/v5"
	"github.com/redis/go-redis/v9"
	"github.com/stretchr/testify/require"
)

func TestCIOIDCVerifierValidatesClaimsLifetimeAndRef(t *testing.T) {
	priv, err := rsa.GenerateKey(rand.Reader, 2048)
	require.NoError(t, err)
	const kid = "github-actions-key-1"
	jwksServer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		_ = json.NewEncoder(w).Encode(map[string]any{
			"keys": []map[string]any{{
				"kty": "RSA",
				"kid": kid,
				"use": "sig",
				"n":   base64.RawURLEncoding.EncodeToString(priv.PublicKey.N.Bytes()),
				"e":   base64.RawURLEncoding.EncodeToString(big.NewInt(int64(priv.PublicKey.E)).Bytes()),
			}},
		})
	}))
	defer jwksServer.Close()

	now := time.Date(2026, 12, 23, 12, 0, 0, 0, time.UTC)
	verifier := &CIOIDCVerifier{
		Issuer:      "https://token.actions.githubusercontent.com",
		JWKSURL:     jwksServer.URL,
		Audience:    "https://admin.opennavo.com",
		Repository:  "opennavo/OpenNavo",
		AllowedRefs: []string{"refs/tags/desktop-v*"},
		Environment: "production",
		HTTPClient:  jwksServer.Client(),
		Now:         func() time.Time { return now },
	}
	sign := func(claims CIOIDCClaims) string {
		tok := jwt.NewWithClaims(jwt.SigningMethodRS256, claims)
		tok.Header["kid"] = kid
		signed, signErr := tok.SignedString(priv)
		require.NoError(t, signErr)
		return signed
	}
	base := func() CIOIDCClaims {
		return CIOIDCClaims{
			Repository:  "opennavo/OpenNavo",
			Ref:         "refs/tags/desktop-v1.2.3",
			Environment: "production",
			RegisteredClaims: jwt.RegisteredClaims{
				Issuer:    "https://token.actions.githubusercontent.com",
				Audience:  jwt.ClaimStrings{"https://admin.opennavo.com"},
				ID:        "jti-1",
				IssuedAt:  jwt.NewNumericDate(now.Add(-time.Minute)),
				ExpiresAt: jwt.NewNumericDate(now.Add(5 * time.Minute)),
			},
		}
	}

	got, err := verifier.Verify(context.Background(), sign(base()))
	require.NoError(t, err)
	require.Equal(t, "refs/tags/desktop-v1.2.3", got.Ref)

	wrongRepo := base()
	wrongRepo.Repository = "attacker/fork"
	_, err = verifier.Verify(context.Background(), sign(wrongRepo))
	require.Error(t, err)

	wrongRef := base()
	wrongRef.Ref = "refs/heads/main"
	_, err = verifier.Verify(context.Background(), sign(wrongRef))
	require.Error(t, err)

	wrongEnv := base()
	wrongEnv.Environment = "staging"
	_, err = verifier.Verify(context.Background(), sign(wrongEnv))
	require.Error(t, err)

	tooLong := base()
	tooLong.ExpiresAt = jwt.NewNumericDate(now.Add(2 * time.Hour))
	_, err = verifier.Verify(context.Background(), sign(tooLong))
	require.Error(t, err)
}

func TestCIOIDCVerifierHardensJWKSCachingSingleflightAndJTI(t *testing.T) {
	priv1, err := rsa.GenerateKey(rand.Reader, 2048)
	require.NoError(t, err)
	priv2, err := rsa.GenerateKey(rand.Reader, 2048)
	require.NoError(t, err)

	var hits atomic.Int32
	var publishKey2 atomic.Bool
	jwksServer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		hits.Add(1)
		// Small delay so concurrent requests reliably overlap inside singleflight.
		time.Sleep(20 * time.Millisecond)
		keys := []map[string]any{{
			"kty": "RSA",
			"kid": "kid-1",
			"use": "sig",
			"n":   base64.RawURLEncoding.EncodeToString(priv1.PublicKey.N.Bytes()),
			"e":   base64.RawURLEncoding.EncodeToString(big.NewInt(int64(priv1.PublicKey.E)).Bytes()),
		}}
		if publishKey2.Load() {
			keys = append(keys, map[string]any{
				"kty": "RSA",
				"kid": "kid-2",
				"use": "sig",
				"n":   base64.RawURLEncoding.EncodeToString(priv2.PublicKey.N.Bytes()),
				"e":   base64.RawURLEncoding.EncodeToString(big.NewInt(int64(priv2.PublicKey.E)).Bytes()),
			})
		}
		_ = json.NewEncoder(w).Encode(map[string]any{"keys": keys})
	}))
	defer jwksServer.Close()

	var mu sync.Mutex
	now := time.Date(2026, 12, 23, 12, 0, 0, 0, time.UTC)
	advance := func(d time.Duration) {
		mu.Lock()
		now = now.Add(d)
		mu.Unlock()
	}
	getNow := func() time.Time {
		mu.Lock()
		defer mu.Unlock()
		return now
	}

	verifier := &CIOIDCVerifier{
		Issuer:     "https://token.actions.githubusercontent.com",
		JWKSURL:    jwksServer.URL,
		Audience:   "https://admin.opennavo.com",
		Repository: "opennavo/OpenNavo",
		HTTPClient: jwksServer.Client(),
		Now:        getNow,
	}

	signWith := func(key *rsa.PrivateKey, kid, jti string) string {
		current := getNow()
		tok := jwt.NewWithClaims(jwt.SigningMethodRS256, CIOIDCClaims{
			Repository: "opennavo/OpenNavo",
			Ref:        "refs/heads/main",
			RegisteredClaims: jwt.RegisteredClaims{
				Issuer:    "https://token.actions.githubusercontent.com",
				Audience:  jwt.ClaimStrings{"https://admin.opennavo.com"},
				ID:        jti,
				IssuedAt:  jwt.NewNumericDate(current.Add(-time.Minute)),
				ExpiresAt: jwt.NewNumericDate(current.Add(5 * time.Minute)),
			},
		})
		tok.Header["kid"] = kid
		signed, signErr := tok.SignedString(key)
		require.NoError(t, signErr)
		return signed
	}

	// Internal HS256 admin JWT must be rejected cheaply without ever hitting JWKS.
	hsToken, err := jwt.NewWithClaims(jwt.SigningMethodHS256, jwt.RegisteredClaims{Subject: "1"}).SignedString([]byte("secret-key-32-bytes-minimum-value"))
	require.NoError(t, err)
	require.False(t, LooksLikeCIOIDCToken(hsToken))
	_, err = verifier.Verify(context.Background(), hsToken)
	require.Error(t, err)
	require.Equal(t, int32(0), hits.Load())

	// First valid OIDC call fetches JWKS once; repeated calls reuse cache.
	_, err = verifier.Verify(context.Background(), signWith(priv1, "kid-1", "jti-1"))
	require.NoError(t, err)
	_, err = verifier.Verify(context.Background(), signWith(priv1, "kid-1", "jti-2"))
	require.NoError(t, err)
	require.Equal(t, int32(1), hits.Load())

	// Forged unknown kids within min refresh interval must NOT trigger any JWKS fetch.
	for i := 0; i < 10; i++ {
		_, err = verifier.Verify(context.Background(), signWith(priv1, "forged-kid-"+string(rune('a'+i)), "jti-x"))
		require.Error(t, err)
	}
	require.Equal(t, int32(1), hits.Load())

	// After min refresh interval, concurrent unknown-kid requests coalesce into ONE JWKS fetch via singleflight.
	advance(jwksMinRefreshInterval + time.Second)
	var wg sync.WaitGroup
	for i := 0; i < 8; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			_, _ = verifier.Verify(context.Background(), signWith(priv1, "still-unknown-kid", "jti-y"))
		}()
	}
	wg.Wait()
	require.Equal(t, int32(2), hits.Load())

	// Same unknown kid stays negative-cached even after another min refresh interval (< unknownKidTTL).
	advance(jwksMinRefreshInterval + time.Second)
	_, err = verifier.Verify(context.Background(), signWith(priv1, "still-unknown-kid", "jti-y2"))
	require.Error(t, err)
	require.Equal(t, int32(2), hits.Load())

	// Legitimate key rotation to kid-2 succeeds once min refresh interval elapses.
	publishKey2.Store(true)
	_, err = verifier.Verify(context.Background(), signWith(priv2, "kid-2", "jti-rot"))
	require.NoError(t, err)
	require.Equal(t, int32(3), hits.Load())

	// When Redis replay protection is configured, missing jti must fail closed before touching Redis.
	verifier.Redis = redis.NewClient(&redis.Options{Addr: "127.0.0.1:1"})
	t.Cleanup(func() { _ = verifier.Redis.Close() })
	_, err = verifier.Verify(context.Background(), signWith(priv2, "kid-2", ""))
	require.ErrorContains(t, err, "jti missing")
}
