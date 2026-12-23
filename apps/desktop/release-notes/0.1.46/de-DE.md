## Verbesserungen

- Der iPhone-Manager liest Fotos, freigegebene App-Dateien und Absturzprotokolle jetzt über den nativen Dateidienst des Geräts (mit Fallback auf Hilfswerkzeuge) und vermeidet dadurch wiederholte Hilfsprozesse und doppelte USB-Scanvorgänge. Fotoscans und das Laden freigegebener Ordner zeigen eigene Fortschrittsmeldungen, und „Dateifreigabe“ wird erst beim Öffnen geladen.
- Die Bereinigung führt nur einen laufenden tiefen Scan aus, deaktiviert Bereinigen und Neu scannen während des Scans, wiederholt fehlgeschlagene Scans nicht automatisch und aktualisiert den Bereinigungsplan nach der Ausführung. Der Bestätigungsdialog fokussiert zuerst Abbrechen und kann während des Absendens nicht geschlossen werden.
- Bestätigungsfenster für Anfragen von KI-Apps, Weblinks und destruktive Aktionen öffnen jetzt zentriert auf dem Bildschirm des Hauptfensters und über Vollbild-Apps; die Schaltfläche „Erlauben“ wird erst aktiv, nachdem das Fenster angezeigt und fokussiert wurde.
- Der Versionsverlauf kennzeichnet jetzt Releases, die über die offizielle Release-API einer App bezogen wurden.

## Korrekturen

- Foto- und Videovorschauen prüfen jetzt, ob heruntergeladene Dateien echte Medien sind, führen die macOS-Vorschauwerkzeuge in einer eingeschränkten Sandbox aus und passen Übertragungszeitlimits für große Dateien über langsamere WLAN- oder USB-2.0-Verbindungen an.
- Freigegebene Ordner erscheinen während des Ladens nicht mehr leer; Live-Foto-Paare und Begleitdateien bleiben erhalten, wenn eine Dateiabfrage fehlschlägt, und unlesbare Ordner oder abgebrochene Übertragungen melden einen Fehler statt einer unvollständigen Bereinigungsliste.
- Adressen benutzerdefinierter Mirrors müssen jetzt HTTPS verwenden. Beim Upgrade werden alte HTTP-Einträge entfernt und ein unsicherer aktiver Mirror auf Offiziell zurückgesetzt; die Homebrew-Installation versucht jetzt immer zuerst den offiziellen Installer und fällt nur bei Fehlern auf den konfigurierten Mirror zurück.
- Die Archivierung von Absturzprotokollen bevorzugt jetzt den nativen Dateidienst des Geräts (mit Fallback auf ein Hilfswerkzeug), kopiert bereits archivierte Protokolle nicht erneut und lässt die Protokolle auf dem Gerät unverändert.
- Weitreichende Dateipfadberechtigungen wurden aus dem Hauptfenster entfernt, und temporäre Hilfsfenster werden nicht mehr in gespeicherten Positionen und Größen wiederhergestellt.
