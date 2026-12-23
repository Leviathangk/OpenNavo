## Améliorations

- Le Gestionnaire iPhone lit désormais les photos, les fichiers partagés des apps et les journaux de plantage via le service de fichiers natif de l’appareil (avec repli sur les outils auxiliaires), ce qui réduit les lancements répétés d’outils et les analyses USB en double. L’analyse des photos et le chargement des dossiers partagés affichent des messages de progression dédiés, et le partage de fichiers n’est chargé qu’à l’ouverture de son onglet.
- Le nettoyage conserve une seule analyse approfondie en cours, désactive Nettoyer et Relancer l’analyse pendant l’analyse, arrête les nouvelles tentatives automatiques après un échec et actualise le plan de nettoyage après l’exécution. La boîte de confirmation place d’abord le focus sur Annuler et ne peut pas être fermée pendant l’envoi de la demande de nettoyage.
- Les fenêtres de confirmation pour les demandes d’apps d’IA, les liens web et les actions destructrices s’ouvrent désormais au centre de l’écran de la fenêtre principale et au-dessus des apps en plein écran ; le bouton Autoriser n’est activé qu’après l’affichage et la prise de focus de la fenêtre.
- L’historique des versions identifie désormais les versions obtenues depuis l’API de publication officielle d’une app.

## Corrections

- Les aperçus de photos et de vidéos vérifient désormais que les fichiers téléchargés sont de vrais médias, exécutent les utilitaires d’aperçu macOS dans un bac à sable restreint et adaptent les délais de transfert pour les gros fichiers sur Wi‑Fi ou USB 2.0 plus lents.
- Les dossiers partagés n’apparaissent plus comme vides pendant leur chargement ; les paires Live Photo et fichiers associés sont conservés si la consultation d’un fichier échoue, et les dossiers illisibles ou transferts interrompus affichent une erreur au lieu d’une liste de nettoyage incomplète.
- Les adresses de miroirs personnalisés doivent désormais utiliser HTTPS. Lors de la mise à jour, les anciennes entrées HTTP sont supprimées et un miroir actif non sécurisé est réinitialisé sur Officiel ; l’installation de Homebrew essaie désormais toujours d’abord l’installateur officiel et ne revient au miroir configuré qu’en cas d’échec.
- L’archivage des journaux de plantage privilégie désormais le service natif de l’appareil (avec repli sur un outil auxiliaire), évite de recopier les journaux déjà archivés et ne modifie pas les journaux de l’appareil.
- Les permissions de chemins de fichiers trop larges ont été retirées de la fenêtre principale, et les fenêtres auxiliaires temporaires sont exclues de la restauration de position et de taille.
