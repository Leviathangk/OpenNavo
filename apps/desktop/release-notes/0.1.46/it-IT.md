## Miglioramenti

- Gestione iPhone ora legge foto, file condivisi delle app e log di crash tramite il servizio file nativo del dispositivo (con fallback agli strumenti ausiliari), riducendo i processi ausiliari ripetuti e le scansioni USB duplicate. La scansione delle foto e il caricamento delle cartelle condivise mostrano messaggi di avanzamento dedicati, e File condivisi viene caricato solo all’apertura della scheda.
- La pulizia mantiene una sola scansione approfondita in corso, disattiva Pulisci e Riscansiona durante la scansione, interrompe i tentativi automatici dopo un errore e aggiorna il piano di pulizia dopo l’esecuzione. La finestra di conferma mette prima a fuoco Annulla e non può essere chiusa mentre la richiesta di pulizia viene inviata.
- Le finestre di conferma per richieste di app IA, link web e azioni distruttive si aprono ora centrate sullo schermo della finestra principale e sopra le app a schermo intero; il pulsante Consenti si attiva solo dopo che la finestra è stata mostrata e ha ricevuto il focus.
- La cronologia delle versioni ora identifica le release ottenute dall’API di rilascio ufficiale di un’app.

## Correzioni

- Le anteprime di foto e video ora verificano che i file scaricati siano media reali, eseguono gli strumenti di anteprima di macOS in una sandbox limitata e adattano i timeout di trasferimento per i file grandi su Wi‑Fi o USB 2.0 più lenti.
- Le cartelle condivise non appaiono più vuote durante il caricamento; le coppie Live Photo e i file associati vengono conservati se la consultazione di un file fallisce, e cartelle illeggibili o trasferimenti interrotti mostrano un errore invece di una lista di pulizia incompleta.
- Gli indirizzi degli specchi personalizzati ora devono usare HTTPS. All’aggiornamento le vecchie voci HTTP vengono rimosse e uno specchio attivo non sicuro torna su Ufficiale; l’installazione di Homebrew ora prova sempre prima il programma di installazione ufficiale e ricorre allo specchio configurato solo in caso di errore.
- L’archiviazione dei log di crash ora preferisce il servizio nativo del dispositivo (con fallback a uno strumento ausiliario), evita di ricopiare log già archiviati e non modifica i log sul dispositivo.
- Sono stati rimossi i permessi troppo ampi sui percorsi di file dalla finestra principale e le finestre ausiliarie temporanee sono escluse dal ripristino di posizione e dimensioni.
