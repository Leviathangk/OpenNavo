package auth

import (
	"context"
	"crypto/rsa"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"math/big"
	"net/http"
	"path"
	"strings"
	"sync"
	"time"

	"github.com/golang-jwt/jwt/v5"
	"github.com/redis/go-redis/v9"
	"golang.org/x/sync/singleflight"
)

const (
	defaultGitHubOIDCIssuer = "https://token.actions.githubusercontent.com"
	maxCIOIDCLifetime       = 15 * time.Minute
	jwksCacheTTL            = 10 * time.Minute
	jwksMinRefreshInterval  = 30 * time.Second
	jwksUnknownKidTTL       = 60 * time.Second
	maxUnknownKids          = 256
)

// CIOIDCClaims captures the GitHub Actions OIDC fields enforced before admitting a CI call.
type CIOIDCClaims struct {
	Repository  string `json:"repository"`
	Ref         string `json:"ref"`
	Environment string `json:"environment"`
	SHA         string `json:"sha"`
	Actor       string `json:"actor"`
	WorkflowRef string `json:"job_workflow_ref"`
	jwt.RegisteredClaims
}

// CIOIDCVerifier verifies short-lived GitHub Actions OIDC bearer tokens against the provider JWKS.
type CIOIDCVerifier struct {
	Issuer      string
	JWKSURL     string
	Audience    string
	Repository  string
	AllowedRefs []string
	Environment string
	HTTPClient  *http.Client
	Redis       *redis.Client
	Now         func() time.Time

	mu            sync.RWMutex
	keys          map[string]*rsa.PublicKey
	fetchedAt     time.Time
	lastAttemptAt time.Time
	unknownKids   map[string]time.Time
	refreshGroup  singleflight.Group
}

// LooksLikeCIOIDCToken cheaply checks whether rawToken has the JWT header structure of an RSA OIDC
// token (RS256/RS384/RS512 with a bounded non-empty kid) without touching the network or JWKS cache.
// Internal admin JWTs use HS256 and are rejected immediately.
func LooksLikeCIOIDCToken(rawToken string) bool {
	if rawToken == "" || len(rawToken) > 16384 {
		return false
	}
	headerSeg, rest, ok := strings.Cut(rawToken, ".")
	if !ok || headerSeg == "" || len(headerSeg) > 2048 {
		return false
	}
	payloadSeg, sigSeg, ok := strings.Cut(rest, ".")
	if !ok || payloadSeg == "" || sigSeg == "" || strings.Contains(sigSeg, ".") {
		return false
	}
	rawHeader, err := base64.RawURLEncoding.DecodeString(headerSeg)
	if err != nil || len(rawHeader) == 0 || len(rawHeader) > 2048 {
		return false
	}
	var hdr struct {
		Alg string `json:"alg"`
		Kid string `json:"kid"`
	}
	if err := json.Unmarshal(rawHeader, &hdr); err != nil {
		return false
	}
	switch hdr.Alg {
	case "RS256", "RS384", "RS512":
	default:
		return false
	}
	return hdr.Kid != "" && len(hdr.Kid) <= 256
}

func (v *CIOIDCVerifier) now() time.Time {
	if v != nil && v.Now != nil {
		return v.Now().UTC()
	}
	return time.Now().UTC()
}

func (v *CIOIDCVerifier) issuer() string {
	if v == nil || strings.TrimSpace(v.Issuer) == "" {
		return defaultGitHubOIDCIssuer
	}
	return strings.TrimRight(strings.TrimSpace(v.Issuer), "/")
}

func (v *CIOIDCVerifier) jwksURL() string {
	if v != nil && strings.TrimSpace(v.JWKSURL) != "" {
		return strings.TrimSpace(v.JWKSURL)
	}
	return v.issuer() + "/.well-known/jwks"
}

func (v *CIOIDCVerifier) Enabled() bool {
	return v != nil && strings.TrimSpace(v.Repository) != "" && strings.TrimSpace(v.Audience) != ""
}

// Verify checks signature, issuer, audience, expiry (<=15m lifetime), repository, ref, optional
// environment, and single-use jti replay protection when Redis is available (failing closed if jti is absent).
func (v *CIOIDCVerifier) Verify(ctx context.Context, rawToken string) (CIOIDCClaims, error) {
	var claims CIOIDCClaims
	if !v.Enabled() || !LooksLikeCIOIDCToken(rawToken) {
		return claims, errors.New("ci oidc invalid")
	}
	keyFunc := func(token *jwt.Token) (any, error) {
		if _, ok := token.Method.(*jwt.SigningMethodRSA); !ok {
			return nil, errors.New("unexpected signing method")
		}
		kid, _ := token.Header["kid"].(string)
		if kid == "" || len(kid) > 256 {
			return nil, errors.New("missing kid")
		}
		return v.publicKey(ctx, kid)
	}
	parsed, err := jwt.ParseWithClaims(
		rawToken,
		&claims,
		keyFunc,
		jwt.WithValidMethods([]string{"RS256", "RS384", "RS512"}),
		jwt.WithIssuer(v.issuer()),
		jwt.WithAudience(strings.TrimSpace(v.Audience)),
		jwt.WithExpirationRequired(),
		jwt.WithIssuedAt(),
		jwt.WithTimeFunc(v.now),
	)
	if err != nil || parsed == nil || !parsed.Valid {
		return CIOIDCClaims{}, errors.New("ci oidc invalid")
	}
	if claims.IssuedAt == nil || claims.ExpiresAt == nil {
		return CIOIDCClaims{}, errors.New("ci oidc timestamps missing")
	}
	if claims.ExpiresAt.Sub(claims.IssuedAt.Time) <= 0 || claims.ExpiresAt.Sub(claims.IssuedAt.Time) > maxCIOIDCLifetime {
		return CIOIDCClaims{}, errors.New("ci oidc lifetime exceeded")
	}
	if !strings.EqualFold(strings.TrimSpace(claims.Repository), strings.TrimSpace(v.Repository)) {
		return CIOIDCClaims{}, errors.New("ci oidc repository mismatch")
	}
	if env := strings.TrimSpace(v.Environment); env != "" && claims.Environment != env {
		return CIOIDCClaims{}, errors.New("ci oidc environment mismatch")
	}
	if len(v.AllowedRefs) > 0 && !matchesAllowedRef(claims.Ref, v.AllowedRefs) {
		return CIOIDCClaims{}, errors.New("ci oidc ref not allowed")
	}
	if v.Redis != nil {
		jti := strings.TrimSpace(claims.ID)
		if jti == "" {
			return CIOIDCClaims{}, errors.New("ci oidc jti missing")
		}
		sum := sha256.Sum256([]byte(jti))
		ttl := claims.ExpiresAt.Sub(v.now())
		if ttl < time.Minute {
			ttl = time.Minute
		}
		if ttl > maxCIOIDCLifetime+time.Minute {
			ttl = maxCIOIDCLifetime + time.Minute
		}
		ok, err := v.Redis.SetNX(ctx, "ci:oidc:jti:"+hex.EncodeToString(sum[:]), "1", ttl).Result()
		if err != nil || !ok {
			return CIOIDCClaims{}, errors.New("ci oidc replay rejected")
		}
	}
	return claims, nil
}

func matchesAllowedRef(ref string, patterns []string) bool {
	if ref == "" {
		return false
	}
	for _, raw := range patterns {
		pattern := strings.TrimSpace(raw)
		if pattern == "" {
			continue
		}
		if matched, err := path.Match(pattern, ref); err == nil && matched {
			return true
		}
	}
	return false
}

func (v *CIOIDCVerifier) publicKey(ctx context.Context, kid string) (*rsa.PublicKey, error) {
	if kid == "" || len(kid) > 256 {
		return nil, errors.New("invalid kid")
	}
	now := v.now()
	v.mu.RLock()
	fresh := v.keys != nil && now.Sub(v.fetchedAt) < jwksCacheTTL
	key := v.keys[kid]
	negExpiry, negCached := v.unknownKids[kid]
	recentlyAttempted := !v.lastAttemptAt.IsZero() && now.Sub(v.lastAttemptAt) < jwksMinRefreshInterval
	v.mu.RUnlock()

	if fresh {
		if key != nil {
			return key, nil
		}
		if negCached && now.Before(negExpiry) {
			return nil, errors.New("unknown kid")
		}
	}
	if recentlyAttempted {
		if fresh {
			v.recordUnknownKid(kid)
			return nil, errors.New("unknown kid")
		}
		return nil, errors.New("jwks refresh throttled")
	}
	if err := v.refreshJWKSOnce(ctx); err != nil {
		return nil, err
	}
	v.mu.RLock()
	key = v.keys[kid]
	v.mu.RUnlock()
	if key == nil {
		v.recordUnknownKid(kid)
		return nil, errors.New("unknown kid")
	}
	return key, nil
}

func (v *CIOIDCVerifier) recordUnknownKid(kid string) {
	now := v.now()
	v.mu.Lock()
	defer v.mu.Unlock()
	if v.unknownKids == nil {
		v.unknownKids = make(map[string]time.Time)
	}
	if len(v.unknownKids) >= maxUnknownKids {
		for existing, exp := range v.unknownKids {
			if !now.Before(exp) {
				delete(v.unknownKids, existing)
			}
		}
		if len(v.unknownKids) >= maxUnknownKids {
			return
		}
	}
	v.unknownKids[kid] = now.Add(jwksUnknownKidTTL)
}

func (v *CIOIDCVerifier) refreshJWKSOnce(ctx context.Context) error {
	ch := v.refreshGroup.DoChan("jwks", func() (any, error) {
		v.mu.Lock()
		now := v.now()
		if !v.lastAttemptAt.IsZero() && now.Sub(v.lastAttemptAt) < jwksMinRefreshInterval {
			hasFresh := v.keys != nil && now.Sub(v.fetchedAt) < jwksCacheTTL
			v.mu.Unlock()
			if hasFresh {
				return nil, nil
			}
			return nil, errors.New("jwks refresh throttled")
		}
		v.lastAttemptAt = now
		v.mu.Unlock()

		fetchCtx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 5*time.Second)
		defer cancel()
		return nil, v.refreshJWKS(fetchCtx)
	})
	select {
	case res := <-ch:
		return res.Err
	case <-ctx.Done():
		return ctx.Err()
	}
}

func (v *CIOIDCVerifier) refreshJWKS(ctx context.Context) error {
	client := v.HTTPClient
	if client == nil {
		client = &http.Client{Timeout: 5 * time.Second}
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, v.jwksURL(), nil)
	if err != nil {
		return err
	}
	resp, err := client.Do(req) // #nosec G107 -- JWKS URL is configured from operator-validated HTTPS OIDC issuer.
	if err != nil {
		return err
	}
	defer func() { _ = resp.Body.Close() }()
	if resp.StatusCode != http.StatusOK {
		return errors.New("jwks fetch failed")
	}
	var doc struct {
		Keys []struct {
			Kty string `json:"kty"`
			Kid string `json:"kid"`
			Use string `json:"use"`
			N   string `json:"n"`
			E   string `json:"e"`
		} `json:"keys"`
	}
	if err := json.NewDecoder(resp.Body).Decode(&doc); err != nil {
		return err
	}
	loaded := make(map[string]*rsa.PublicKey, len(doc.Keys))
	for _, k := range doc.Keys {
		if k.Kty != "RSA" || k.Kid == "" || (k.Use != "" && k.Use != "sig") {
			continue
		}
		nb, err := base64.RawURLEncoding.DecodeString(k.N)
		if err != nil || len(nb) < 256 {
			continue
		}
		eb, err := base64.RawURLEncoding.DecodeString(k.E)
		if err != nil || len(eb) == 0 || len(eb) > 8 {
			continue
		}
		e := 0
		for _, b := range eb {
			e = (e << 8) | int(b)
		}
		if e < 3 {
			continue
		}
		loaded[k.Kid] = &rsa.PublicKey{N: new(big.Int).SetBytes(nb), E: e}
	}
	if len(loaded) == 0 {
		return errors.New("empty jwks")
	}
	v.mu.Lock()
	v.keys = loaded
	v.fetchedAt = v.now()
	v.unknownKids = nil
	v.mu.Unlock()
	return nil
}
