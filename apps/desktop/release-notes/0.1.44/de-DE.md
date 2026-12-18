## Korrekturen

- App- und Prozesssymbole werden jetzt im Systemmonitor (einschließlich des Menüleisten-Panels), in der App-Firewall, bei „Aufräumen“ und in „Abhängigkeiten“ aufgelöst statt durch generische Platzhalter dargestellt.
- Mac-App-Store-Updates für große Apps wie WPS Office scheitern nicht mehr mit `E_UNKNOWN: command_output_limit`; große Dateilisten von Paketen werden gestreamt, statt das Befehlsausgabelimit zu erreichen.
- Der iPhone-Manager liest Batterie-, Speicher- und Sicherheitsdaten zuverlässiger über eine direkte Geräteverbindung, belässt ungelesene Werte als unbekannt, statt 0 % Batterie anzuzeigen oder ungeprüften Speicher den Systemdaten zuzurechnen, und lässt den Status vertrauenswürdiger Stammzertifikate unbekannt, bis der Vertrauensspeicher des Geräts tatsächlich gelesen wurde.
- Pakete, deren Download im Mac App Store geöffnet wird, zeigen jetzt auf der Website und in der Mac-App Mac-App-Store-Kennzeichnungen und die Aktion „Im Mac App Store laden“ statt „Website-Download“.
