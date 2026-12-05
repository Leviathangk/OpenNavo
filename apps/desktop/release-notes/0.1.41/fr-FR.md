## Nouveautés

- Vous pouvez désormais désactiver **Afficher dans la barre des menus** dans les réglages. Une fois l’icône masquée, OpenNavo quitte lorsque vous fermez la fenêtre ; « Ouvrir à la connexion » le maintient en arrière-plan et ouvre la fenêtre principale au lieu d’afficher une icône dans la barre des menus.

## Améliorations

- « Tout mettre à jour » télécharge désormais à l’avance les mises à jour Homebrew en attente, jusqu’à dix dans l’ordre de la file, si bien qu’un réseau lent ne laisse plus la file inactive entre deux installations. Les installations restent séquentielles, et chaque app en attente indique si elle attend le téléchargement, est en cours de téléchargement, ou est téléchargée et attend l’installation.
- Le nettoyage peut désormais récupérer les caches que les apps en cours d’exécution gardent ouverts : les fichiers non utilisés sont supprimés et seuls ceux qu’un processus utilise réellement sont conservés. Les caches de deltas binaires CoreDevice de Xcode apparaissent aussi dans les caches de développement ; l’accès complet au disque est requis.

## Corrections

- Le changement de mode ou de vitesse des ventilateurs affiche désormais votre choix immédiatement et l’applique dès que l’assistant des ventilateurs confirme la modification, au lieu de conserver l’ancien réglage jusqu’à la mesure suivante. Les mesures des ventilateurs restent également correctes lorsqu’un assistant d’une version précédente tourne encore après une mise à jour.
