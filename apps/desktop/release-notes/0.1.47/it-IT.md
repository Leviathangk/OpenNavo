## Correzioni

- Il Controllo ventole non resta più bloccato su «L’assistente ventole non risponde» e la reinstallazione non fallisce più: la reinstallazione ora attende che macOS completi la deregistrazione del vecchio assistente prima di registrarlo di nuovo, distingue correttamente gli errori di firma e di disponibilità e attende brevemente l’avvio del nuovo assistente.
- La rimozione di un vecchio assistente ventole che rifiuta la firma di OpenNavo non viene più bloccata, e le build non pacchettizzate o non firmate mostrano ora l’assistente come non installato invece che installato ma non reattivo.
- Le modifiche alle impostazioni delle ventole e le azioni sull’assistente eseguite mentre un’altra azione è in corso vengono ora applicate in ordine senza perdere operazioni in coda, e lo stato dell’assistente viene aggiornato dopo errori legati al suo stato.
