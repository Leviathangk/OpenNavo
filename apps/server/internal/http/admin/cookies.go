package admin

import (
	"context"
	"crypto/subtle"
	"net/http"
	"strings"

	"github.com/gin-gonic/gin"
	"github.com/opennavo/opennavo/server/gen/adminapi"
	"github.com/opennavo/opennavo/server/internal/service/auth"
)

const (
	adminAccessCookieName  = "opennavo_admin_access"
	adminRefreshCookieName = "opennavo_admin_refresh"
	adminRefreshCookiePath = "/admin-api/auth"
	adminSessionHeader     = "X-Admin-Session"
)

func wantsCookieSession(c *gin.Context) bool {
	return c != nil && strings.EqualFold(strings.TrimSpace(c.GetHeader(adminSessionHeader)), "cookie")
}

func hasAdminCSRFHeader(c *gin.Context) bool {
	if c == nil {
		return false
	}
	return strings.TrimSpace(c.GetHeader("X-Requested-With")) != "" || wantsCookieSession(c)
}

func isSecureCookieRequest(c *gin.Context, h *Handler) bool {
	if h != nil && h.Auth != nil && h.Auth.Config.AppEnv != "" && h.Auth.Config.AppEnv != "dev" {
		return true
	}
	if c == nil {
		return true
	}
	if c.Request.TLS != nil {
		return true
	}
	return strings.EqualFold(strings.TrimSpace(c.GetHeader("X-Forwarded-Proto")), "https")
}

func (h *Handler) setAuthCookies(c *gin.Context, pair adminapi.LoginToken) {
	if c == nil || h == nil || h.Auth == nil {
		return
	}
	secure := isSecureCookieRequest(c, h)
	accessMaxAge := int(h.Auth.Config.JWTAccessTTL.Seconds())
	if accessMaxAge <= 0 {
		accessMaxAge = 7200
	}
	refreshMaxAge := int(h.Auth.Config.JWTRefreshTTL.Seconds())
	if refreshMaxAge <= 0 {
		refreshMaxAge = 7 * 24 * 3600
	}
	http.SetCookie(c.Writer, &http.Cookie{ // #nosec G124 -- HttpOnly and SameSite=Strict are explicit; Secure follows the deployment TLS/app environment.
		Name:     adminAccessCookieName,
		Value:    pair.Token,
		Path:     "/",
		MaxAge:   accessMaxAge,
		HttpOnly: true,
		Secure:   secure,
		SameSite: http.SameSiteStrictMode,
	})
	http.SetCookie(c.Writer, &http.Cookie{ // #nosec G124 -- HttpOnly and SameSite=Strict are explicit; Secure follows the deployment TLS/app environment.
		Name:     adminRefreshCookieName,
		Value:    pair.RefreshToken,
		Path:     adminRefreshCookiePath,
		MaxAge:   refreshMaxAge,
		HttpOnly: true,
		Secure:   secure,
		SameSite: http.SameSiteStrictMode,
	})
}

func (h *Handler) clearAuthCookies(c *gin.Context) {
	if c == nil {
		return
	}
	secure := isSecureCookieRequest(c, h)
	http.SetCookie(c.Writer, &http.Cookie{ // #nosec G124 -- HttpOnly and SameSite=Strict are explicit; Secure follows the deployment TLS/app environment.
		Name:     adminAccessCookieName,
		Value:    "",
		Path:     "/",
		MaxAge:   -1,
		HttpOnly: true,
		Secure:   secure,
		SameSite: http.SameSiteStrictMode,
	})
	http.SetCookie(c.Writer, &http.Cookie{ // #nosec G124 -- HttpOnly and SameSite=Strict are explicit; Secure follows the deployment TLS/app environment.
		Name:     adminRefreshCookieName,
		Value:    "",
		Path:     adminRefreshCookiePath,
		MaxAge:   -1,
		HttpOnly: true,
		Secure:   secure,
		SameSite: http.SameSiteStrictMode,
	})
}

func accessTokenFromRequest(c *gin.Context) (token string, fromCookie bool) {
	if c == nil {
		return "", false
	}
	if bearer := auth.Bearer(c.GetHeader("Authorization")); bearer != "" {
		return bearer, false
	}
	if cookie, err := c.Cookie(adminAccessCookieName); err == nil && strings.TrimSpace(cookie) != "" {
		return cookie, true
	}
	return "", false
}

func (h *Handler) authenticateStaticCI(token string) bool {
	if h == nil || token == "" || h.CIToken == "" {
		return false
	}
	return subtle.ConstantTimeCompare([]byte(token), []byte(h.CIToken)) == 1
}

func (h *Handler) authenticateCIOIDC(ctx context.Context, token string) bool {
	if h == nil || token == "" || h.CIOIDC == nil || !h.CIOIDC.Enabled() || !auth.LooksLikeCIOIDCToken(token) {
		return false
	}
	_, err := h.CIOIDC.Verify(ctx, token)
	return err == nil
}

func (h *Handler) authenticateCI(ctx context.Context, token string) bool {
	return h.authenticateStaticCI(token) || h.authenticateCIOIDC(ctx, token)
}
