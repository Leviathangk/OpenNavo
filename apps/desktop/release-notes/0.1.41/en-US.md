## New

- You can now turn off **Show in the menu bar** in Settings. With the icon hidden, OpenNavo quits when you close the window; Launch at login keeps it running in the background and opens the main window instead of showing a menu bar icon.

## Improvements

- Update All now downloads queued Homebrew updates ahead of their turn, up to ten in queue order, so a slow network no longer leaves the queue idle between installs. Installs still run one at a time, and each queued app shows whether it is waiting to download, downloading, or downloaded and waiting to install.
- Clean Up can now reclaim caches that running apps hold open: files that are not in use are deleted, and only the files a process is actually using are kept. Xcode’s CoreDevice binary delta caches are also offered under Developer Caches; Full Disk Access is required.

## Fixes

- Switching fan mode or speed now shows your choice immediately and settles it as soon as the fan helper confirms the change, instead of keeping the previous setting until the next reading. Fan readings also stay correct when a helper from an older version is still running after an update.
