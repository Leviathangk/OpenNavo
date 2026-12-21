package httpserver

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"net/http/httptest"
	"testing"

	"github.com/gin-gonic/gin"
	"github.com/jackc/pgx/v5/pgconn"
	"github.com/opennavo/opennavo/server/internal/domain"
	"github.com/stretchr/testify/require"
)

func TestFailureDetailsIdentifyCausesWithoutPayloads(t *testing.T) {
	for _, item := range []struct {
		cause  error
		reason string
	}{
		{context.DeadlineExceeded, "deadline_exceeded"},
		{context.Canceled, "request_canceled"},
		{&pgconn.PgError{Code: "42501", Message: "private-password-value", Detail: "private-password-value"}, "database_error"},
		{errors.New("private-password-value"), "unexpected_error"},
	} {
		attrs := failureDetails(&domain.OperationError{Operation: "seo_assignment_lookup", Cause: item.cause})
		data, err := json.Marshal(attrs)
		require.NoError(t, err)
		require.Contains(t, string(data), item.reason)
		require.Contains(t, string(data), "seo_assignment_lookup")
		require.NotContains(t, string(data), "private-password-value")
		if item.reason == "database_error" {
			require.Contains(t, string(data), "42501")
		}
	}
}

func TestHandleErrorClassifiesClientCancelAs499WithoutErrorLog(t *testing.T) {
	gin.SetMode(gin.TestMode)

	t.Run("client canceled request context returns 499 and info log", func(t *testing.T) {
		var logs bytes.Buffer
		logger := slog.New(slog.NewJSONHandler(&logs, nil))
		rec := httptest.NewRecorder()
		c, _ := gin.CreateTestContext(rec)
		ctx, cancel := context.WithCancel(context.Background())
		cancel()
		c.Request = httptest.NewRequest("GET", "/api/v1/home", nil).WithContext(ctx)

		handleError(c, logger, fmt.Errorf("query aborted: %w", context.Canceled), false)

		require.Equal(t, statusClientClosedRequest, rec.Code)
		require.Contains(t, logs.String(), `"level":"INFO"`)
		require.Contains(t, logs.String(), `"msg":"request canceled"`)
		require.Contains(t, logs.String(), `"reason":"request_canceled"`)
		require.NotContains(t, logs.String(), `"level":"ERROR"`)
	})

	t.Run("internal cancel while request is live still returns 500 and error log", func(t *testing.T) {
		var logs bytes.Buffer
		logger := slog.New(slog.NewJSONHandler(&logs, nil))
		rec := httptest.NewRecorder()
		c, _ := gin.CreateTestContext(rec)
		c.Request = httptest.NewRequest("GET", "/api/v1/home", nil)

		handleError(c, logger, fmt.Errorf("subtask canceled: %w", context.Canceled), false)

		require.Equal(t, 500, rec.Code)
		require.Contains(t, logs.String(), `"level":"ERROR"`)
		require.Contains(t, logs.String(), `"msg":"request failed"`)
	})
}
