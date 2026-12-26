## Corrections

- Le Contrôle des ventilateurs ne reste plus bloqué sur « L’assistant de ventilation ne répond pas » et la réinstallation n’échoue plus : la réinstallation attend désormais que macOS termine l’annulation d’enregistrement de l’ancien assistant avant de l’enregistrer à nouveau, distingue correctement les erreurs de signature et de disponibilité, et attend brièvement le démarrage du nouvel assistant.
- La suppression d’un ancien assistant de ventilation qui refuse la signature d’OpenNavo n’est plus bloquée ; les versions non empaquetées ou non signées signalent désormais l’assistant comme non installé plutôt que comme installé mais sans réponse.
- Les modifications des réglages des ventilateurs et les actions sur l’assistant effectuées pendant qu’une autre action est en cours sont désormais appliquées dans l’ordre sans perdre les changements en file d’attente, et l’état de l’assistant est actualisé après les erreurs liées à son état.
