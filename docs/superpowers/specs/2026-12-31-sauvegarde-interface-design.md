# Refonte de l'interface des sauvegardes (2026-12-31)

## Pourquoi
L'utilisateur ne comprend pas l'interface actuelle (Paramètres → Sauvegarde) :
trois générations empilées sur une page (sauvegarde manuelle de la
configuration, ancienne « sauvegarde automatique », tâches + rclone + réception
+ restauration + feuille de secours), éditeur de tâche en un long formulaire,
rien ne dit par où commencer ni si tout va bien. Référence voulue : Hyper Backup.

## Objectifs
- Une page **Sauvegarde** à part (`/backup`), entrée de menu (icône
  `DatabaseBackup` ou `ArchiveRestore` de lucide), admins seulement, et sa
  propre **icône/fenêtre dans le mode Bureau**. `/settings?section=backup`
  redirige vers `/backup` (comme `/settings?section=ai` → `/ai`) ; la recherche
  des Paramètres renvoie vers `/backup`.
- En haut : **état global** compréhensible d'un coup d'œil (tout va bien / N
  tâches en alerte, dernière sauvegarde réussie, règle 3-2-1 en une ligne) et
  un bouton principal **« + Nouvelle sauvegarde »**. Page vide : explication en
  2 phrases + ce bouton.
- Onglets : **Tâches** · **Restaurer** · **Destinations** (services en ligne
  rclone) · **Recevoir** (d'un autre RustNVR) · **Secours** (feuille de secours,
  clé, phrase secrète).
- **Tâches** : une carte par tâche : nom, pastille d'état (✓ / ⚠ / en cours avec
  progression), « dernière : il y a 12 min », « prochaine : 03:00 », une phrase
  « Vidéos, images, configuration → Dossier /mnt/nas », message d'erreur en clair
  s'il y en a, boutons Sauvegarder maintenant / Restaurer / Modifier / … (vérifier,
  supprimer).
- **Assistant de création/modification** en étapes : 1 Quoi (configuration,
  vidéos par caméra, images, événements) → 2 Où (type de destination avec une
  phrase d'aide par type, puis ses champs ; test de la destination) → 3 Quand
  (instantané / programmé, fenêtre horaire) → 4 Conservation (suivre la
  rétention du serveur / garder N jours / taille max, expliqué) → 5 Résumé
  (phrase récapitulative, compression, chiffrement) → Enregistrer. Les réglages
  avancés repliés. Modifier une tâche = même assistant, on peut sauter à une
  étape.
- **Restaurer** : choisir une tâche ou « Ouvrir une sauvegarde… » (RestorePanel
  existant), et en bas « Fichier de configuration » = l'ancienne sauvegarde
  manuelle (télécharger / analyser / restaurer un fichier).
- L'ancienne « sauvegarde automatique » de la configuration n'apparaît plus
  comme bloc séparé : c'est déjà une tâche (migration existante).

## Non-objectifs
- Aucune modification du moteur ni de l'API (réutiliser `src/api/` existant).
  Si une donnée manque à l'affichage, la dériver côté interface.

## Contraintes
AGENTS.md : i18n en+fr (clés insérées à la main, jamais `npm run i18n`),
`disabledReason`, pas de fetch hors `src/api/`, pas de nouvelle bibliothèque,
palette fixe, mobile correct. CHANGELOG (Non publiée / version suivante),
FRONTEND.md, docs/FONCTIONNALITES.md si concerné.

## Laissé au constructeur
Découpage des composants (dossier `web/src/components/backup/`), réutilisation
maximale des composants existants (TargetFields, RestorePanel, RcloneServices,
VaultSettings, RecoverySheet).
