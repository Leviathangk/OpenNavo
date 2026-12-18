## Corrections

- Les icônes des apps et processus sont désormais résolues dans la Surveillance du système (y compris le panneau de la barre des menus), le Pare-feu des apps, le Nettoyage et les Dépendances et conflits au lieu d’icônes génériques.
- Les mises à jour du Mac App Store pour les grandes apps comme WPS Office n’échouent plus avec `E_UNKNOWN: command_output_limit` ; les longues listes de fichiers des paquets sont lues en flux au lieu d’atteindre la limite de sortie de commande.
- Le Gestionnaire iPhone lit la batterie, le stockage et la sécurité de manière plus fiable via une connexion directe à l’appareil, garde inconnues les valeurs non lues au lieu d’afficher 0 % de batterie ou d’ajouter le stockage non testé aux Données système, et laisse l’état des certificats racine approuvés inconnu jusqu’à la lecture réelle du magasin de confiance de l’appareil.
- Les paquets dont le téléchargement s’ouvre dans le Mac App Store affichent désormais les libellés Mac App Store et l’action « Télécharger sur le Mac App Store » sur le site et dans l’app Mac, au lieu de « Site officiel ».
