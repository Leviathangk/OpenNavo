## Improvements

- iPhone Manager now reads photos, app shared files and crash logs through the device's native file service (with helper-tool fallbacks), reducing repeated helper launches and duplicate USB scans. Photo scanning and shared-folder loading show dedicated progress messages, and File Sharing loads only when its tab is opened.
- Cleanup keeps a single deep scan in flight, disables Cleanup and Rescan while a scan is running, stops retrying automatically after a failed scan, and refreshes the cleanup plan after execution. Its confirmation dialog focuses Cancel first and cannot be dismissed while the cleanup request is being submitted.
- Confirmation prompts for AI app requests, web links and destructive actions now open centered on the main window's display and above full-screen apps; the Allow button only becomes active after the prompt has been shown and focused.
- Version history now labels releases fetched from an app's official release API.

## Fixes

- Photo and video previews now verify that downloaded files are real media, run the macOS preview utilities in a restricted sandbox, and scale transfer timeouts for large files over slower Wi‑Fi or USB 2.0 connections.
- Shared folders no longer appear empty while loading, Live Photo pairs and companion files are preserved when a file lookup fails, and unreadable folders or interrupted transfers now surface an error instead of producing an incomplete cleanup list.
- Custom mirror addresses must now use HTTPS. On upgrade, legacy HTTP mirror entries are removed and an insecure active mirror resets to Official; Homebrew installation now always tries the official installer first and falls back to the configured mirror only on failure.
- Crash-log archiving now prefers the native device file service (with the helper fallback), avoids re-copying logs that are already archived, and leaves device logs untouched.
- Removed broad file-path permissions from the main window and excluded transient auxiliary windows from saved position and size restoration.
