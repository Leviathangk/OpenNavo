## Fixes

- App icons now resolve for apps and processes in System Monitor (including the menu bar panel), Firewall, Clean Up and Dependencies instead of generic placeholders.
- Mac App Store updates for large apps, such as WPS Office, no longer fail with `E_UNKNOWN: command_output_limit`; large package listings are streamed instead of hitting the command output cap.
- iPhone Manager reads battery, storage and security details more reliably over a direct device connection, keeps unread values unknown instead of showing 0% battery or folding untested storage into System Data, and leaves trusted root certificate status unknown until the device Trust Store is actually read.
- Packages whose download opens in the Mac App Store now show Mac App Store labels and a “Download on the Mac App Store” action on the website and in the Mac app, instead of “Website download”.
