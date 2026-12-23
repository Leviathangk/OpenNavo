package admin

import (
	"crypto/rand"
	"crypto/rsa"
	"encoding/base64"
	"encoding/json"
	"math/big"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/gin-gonic/gin"
	"github.com/golang-jwt/jwt/v5"
	"github.com/opennavo/opennavo/server/internal/config"
	"github.com/opennavo/opennavo/server/internal/service/auth"
	"github.com/stretchr/testify/require"
)

func TestMiddlewareScopesCIOIDCToAllowedRoutesAndSkipsAdminJWT(t *testing.T) {
	gin.SetMode(gin.TestMode)
	priv, err := rsa.GenerateKey(rand.Reader, 2048)
	require.NoError(t, err)

	var jwksHits atomic.Int32
	jwksServer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		jwksHits.Add(1)
		_ = json.NewEncoder(w).Encode(map[string]any{
			"keys": []map[string]any{{
				"kty": "RSA",
				"kid": "gh-key-1",
				"use": "sig",
				"n":   base64.RawURLEncoding.EncodeToString(priv.PublicKey.N.Bytes()),
				"e":   base64.RawURLEncoding.EncodeToString(big.NewInt(int64(priv.PublicKey.E)).Bytes()),
			}},
		})
	}))
	defer jwksServer.Close()

	now := time.Now().UTC()
	ciOIDC := &auth.CIOIDCVerifier{
		Issuer:     "https://token.actions.githubusercontent.com",
		JWKSURL:    jwksServer.URL,
		Audience:   "https://admin.opennavo.com",
		Repository: "opennavo/OpenNavo",
		HTTPClient: jwksServer.Client(),
		Now:        func() time.Time { return now },
	}
	authSvc, err := auth.New(nil, config.Config{JWTSecret: strings.Repeat("t", 32)})
	require.NoError(t, err)

	h := &Handler{Auth: authSvc, CIOIDC: ciOIDC}
	router := gin.New()
	router.Use(h.Middleware(nil))
	router.GET("/admin-api/packages", func(c *gin.Context) { c.Status(http.StatusOK) })
	router.POST("/admin-api/desktop-releases", func(c *gin.Context) {
		c.JSON(http.StatusOK, gin.H{"code": "0000", "ci": c.GetBool("adminCI")})
	})

	signRSA := func(kid string) string {
		tok := jwt.NewWithClaims(jwt.SigningMethodRS256, auth.CIOIDCClaims{
			Repository: "opennavo/OpenNavo",
			Ref:        "refs/heads/main",
			RegisteredClaims: jwt.RegisteredClaims{
				Issuer:    "https://token.actions.githubusercontent.com",
				Audience:  jwt.ClaimStrings{"https://admin.opennavo.com"},
				ID:        "jti-middleware-1",
				IssuedAt:  jwt.NewNumericDate(now.Add(-time.Minute)),
				ExpiresAt: jwt.NewNumericDate(now.Add(5 * time.Minute)),
			},
		})
		tok.Header["kid"] = kid
		signed, signErr := tok.SignedString(priv)
		require.NoError(t, signErr)
		return signed
	}

	// 1. Forged RS256 Bearer on a non-CI route must NEVER touch JWKS.
	req := httptest.NewRequest(http.MethodGet, "/admin-api/packages", nil)
	req.Header.Set("Authorization", "Bearer "+signRSA("forged-non-ci-kid"))
	rec := httptest.NewRecorder()
	router.ServeHTTP(rec, req)
	require.Equal(t, int32(0), jwksHits.Load())

	// 2. HS256 admin JWT on a CI route must NEVER touch JWKS.
	hsToken, err := jwt.NewWithClaims(jwt.SigningMethodHS256, jwt.RegisteredClaims{Subject: "1"}).SignedString([]byte("wrong-secret"))
	require.NoError(t, err)
	req = httptest.NewRequest(http.MethodPost, "/admin-api/desktop-releases", nil)
	req.Header.Set("Authorization", "Bearer "+hsToken)
	rec = httptest.NewRecorder()
	router.ServeHTTP(rec, req)
	require.Equal(t, int32(0), jwksHits.Load())

	// 3. Valid OIDC JWT on a CI route authenticates and sets adminCI.
	req = httptest.NewRequest(http.MethodPost, "/admin-api/desktop-releases", nil)
	req.Header.Set("Authorization", "Bearer "+signRSA("gh-key-1"))
	rec = httptest.NewRecorder()
	router.ServeHTTP(rec, req)
	require.Equal(t, http.StatusOK, rec.Code)
	require.Contains(t, rec.Body.String(), `"ci":true`)
	require.Equal(t, int32(1), jwksHits.Load())
}
