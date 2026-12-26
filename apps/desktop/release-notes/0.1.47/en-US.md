## Fixes

- Fixed Fan Control getting stuck on an unresponsive fan helper or failing to reinstall it: reinstalling now waits for macOS to finish unregistering the previous helper before registering again, distinguishes signature and availability errors accurately, and waits briefly for the newly started helper to come up.
- Removing a stale fan helper that rejects OpenNavo's signature is no longer blocked, and unbundled or unsigned builds now report the helper as not installed instead of installed but unresponsive.
- Fan setting changes and helper actions made while another action is still running are now applied in order without dropping queued changes, and the helper status refreshes after state-related errors.
