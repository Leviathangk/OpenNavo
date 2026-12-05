## Neu

- In den Einstellungen lässt sich **In der Menüleiste anzeigen** jetzt ausschalten. Ist das Symbol ausgeblendet, beendet sich OpenNavo beim Schließen des Fensters; „Bei Anmeldung starten“ lässt es im Hintergrund weiterlaufen und öffnet das Hauptfenster, statt ein Symbol in der Menüleiste anzuzeigen.

## Verbesserungen

- „Alle aktualisieren“ lädt jetzt wartende Homebrew-Updates vorab herunter, bis zu zehn in Warteschlangenreihenfolge. So bleibt die Warteschlange bei langsamem Netzwerk nicht mehr zwischen Installationen stehen. Installationen laufen weiterhin nacheinander, und jede wartende App zeigt an, ob sie auf den Download wartet, gerade heruntergeladen wird oder heruntergeladen wurde und auf die Installation wartet.
- Die Bereinigung kann jetzt Caches freigeben, die laufende Apps geöffnet halten: Nicht verwendete Dateien werden gelöscht, und nur Dateien, die ein Prozess tatsächlich nutzt, bleiben erhalten. Die CoreDevice-Binär-Delta-Caches von Xcode werden ebenfalls unter Entwickler-Caches angeboten; dafür ist Vollzugriff auf die Festplatte erforderlich.

## Korrekturen

- Beim Wechsel von Lüftermodus oder Drehzahl wird die Auswahl jetzt sofort angezeigt und übernommen, sobald der Lüfterhelfer die Änderung bestätigt, statt bis zur nächsten Messung die vorherige Einstellung zu zeigen. Auch die Lüftermesswerte bleiben korrekt, wenn nach einem Update noch ein Helfer aus einer älteren Version läuft.
