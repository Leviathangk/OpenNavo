## Novità

- Ora puoi disattivare **Mostra nella barra dei menu** nelle Impostazioni. Con l’icona nascosta, OpenNavo si chiude quando chiudi la finestra; «Avvia al login» lo mantiene in background e apre la finestra principale invece di mostrare un’icona nella barra dei menu.

## Miglioramenti

- «Aggiorna tutto» ora scarica in anticipo gli aggiornamenti Homebrew in coda, fino a dieci nell’ordine della coda, così una rete lenta non lascia più la coda inattiva tra un’installazione e l’altra. Le installazioni restano una alla volta e ogni app in coda mostra se è in attesa del download, se è in fase di download o se è già scaricata e attende l’installazione.
- La pulizia ora può recuperare le cache che le app in esecuzione tengono aperte: i file non in uso vengono eliminati e restano solo quelli realmente usati da un processo. Anche le cache dei delta binari CoreDevice di Xcode compaiono tra le cache per sviluppatori; è richiesto l’Accesso completo al disco.

## Correzioni

- Cambiando modalità o velocità delle ventole, la scelta viene ora mostrata subito e applicata appena l’helper delle ventole conferma la modifica, invece di mantenere l’impostazione precedente fino alla lettura successiva. Anche le letture delle ventole restano corrette quando, dopo un aggiornamento, è ancora in esecuzione un helper di una versione precedente.
