## Korrekturen

- Die Lüftersteuerung bleibt nicht mehr auf „Der Lüfterhelfer antwortet nicht“ hängen und die Neuinstallation schlägt nicht mehr fehl: Die Neuinstallation wartet jetzt, bis macOS die alte Registrierung des Helfers abgeschlossen hat, bevor sie ihn erneut registriert, unterscheidet Signatur- und Verfügbarkeitsfehler korrekt und wartet kurz auf den Start des neuen Helfers.
- Das Entfernen eines alten Lüfterhelfers, der die Signatur von OpenNavo ablehnt, wird nicht mehr blockiert; nicht gebündelte oder unsignierte Builds melden den Helfer jetzt als nicht installiert statt als installiert, aber nicht reagierend.
- Änderungen der Lüftereinstellungen und Helferaktionen, die während einer laufenden anderen Aktion ausgeführt werden, werden jetzt der Reihe nach angewendet, ohne Änderungen in der Warteschlange zu verlieren, und der Helferstatus wird nach zustandsbezogenen Fehlern aktualisiert.
