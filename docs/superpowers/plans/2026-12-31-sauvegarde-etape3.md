# Sauvegarde intégrée, étape 3 : restauration complète et vérification — plan

> Pour l'exécutant : TDD, commits fréquents, compilation **une seule à la fois** avec `~/bin/cargo-doux`. Lire `AGENTS.md`.

**Spec :** [../specs/2026-12-31-sauvegarde-design.md](../specs/2026-12-31-sauvegarde-design.md) §« Restauration », §« Vérification ». Étapes 1 et 2 faites (moteur, dossier, S3, récepteur RustNVR).

**But :** depuis l'interface, sans SSH, y compris sur une installation neuve (une fois l'administrateur créé) : ouvrir une sauvegarde (tâche existante, ou destination décrite à la main + phrase secrète **ou** clé de secours), voir ce qu'elle contient, restaurer la configuration, la base, des vidéos (par caméra et jours) et les images ; vérifier régulièrement que les sauvegardes se relisent.

## Décisions

1. **Clé de secours suffisante** : le manifeste gagne `passphrase: <blob chiffré par la clé maîtresse>` (la phrase, format `.rnvr` en base64), écrit avec le reste du manifeste. Avec la seule clé de secours on retrouve la phrase, donc on ouvre aussi les `.rnvrbak`. Ancien manifeste sans ce champ : la configuration demande la phrase.
2. **Session de restauration** en mémoire (une à la fois, expire après 1 h sans usage) : destination (`target_of` d'une tâche, ou une `BackupTargetConfig` donnée), origine (lue de la tâche, ou donnée ; si absente et un seul manifeste à la racine, celui-là), clé maîtresse + clés précédentes du manifeste (un fichier qui ne se déchiffre pas avec l'une est essayé avec les autres), phrase. Le décodage d'un fichier se fait d'après son nom (`.zst`, `.rnvr`) : marche aussi pour les vidéos en clair d'un récepteur RustNVR.
3. **Catalogue** : une seule liste de `<origine>/` par session (gardée en mémoire) → configurations (`config/…rnvrbak`, et `.rustnvr-backups/rustnvr-config-*.rnvrbak` de l'ancienne sauvegarde automatique), copies de la base, caméras (noms du manifeste) avec leurs jours (fichiers, octets), images (nombres).
4. **Configuration** : le fichier choisi est téléchargé puis passé aux fonctions **existantes** `backups::inspect` / `backups::restore` (aperçu fichier par fichier, choix, prise en compte au redémarrage, bandeau `config_restored`). Rien de neuf côté format.
5. **Base** : téléchargée et décodée dans `<data_dir>/rustnvr.db.restore` (vérifiée : en-tête SQLite, `PRAGMA integrity_check` en ouvrant une copie). Au **démarrage** suivant, avant `Database::open_after` : l'ancienne base (`rustnvr.db`, `-wal`, `-shm`) devient `rustnvr.db.before-restore-<horodatage>` (gardée), la restaurée prend sa place ; une fois ouverte, sessions, `backup_files` et `backup_pending_deletes` sont vidés (le premier passage complet reconstruit l'état d'envoi en listant la destination). Les comptes de la sauvegarde remplacent les comptes actuels : l'interface le dit avant. Bandeau de redémarrage (`set_config_restored`).
6. **Vidéos** : par caméra (renommable : `vers` une autre caméra, `[a-z0-9_-]`) et plage de jours. Écrites dans la destination d'enregistrement de la caméra si elle existe ici (première non file d'envoi), sinon le disque local, en `.part` → fsync → renommage ; un fichier déjà présent est sauté (reprise possible). L'index est réconcilié à la fin. Case **« protéger les vidéos restaurées »** (cochée par défaut) : une période protégée (`Database::protect`, note « Restaurée le … ») par caméra et plage, pour que la rétention locale ne les efface pas aussitôt.
7. **Images** : vignettes vers `<data_dir>/thumbnails/` (utile avec la base restaurée), time-lapses vers le dossier des time-lapses de la destination locale.
8. **Tâche de fond** unique, basse priorité (le `Worker` du moteur ou un fil `restore`), débit libre, progression (`files_done/total`, `bytes_done/total`, fichier en cours, erreurs) ; annulable ; les erreurs d'un fichier n'arrêtent pas le reste (listées, 50 au plus).
9. **Vérification périodique** (spec) : par tâche, une fois par semaine (réglable 1–30 jours, `verify_every_days`, défaut 7) et à la demande : jusqu'à 5 fichiers tirés au hasard dans le ledger (`Ledger::sample`) relus et décodés en entier (les étiquettes Poly1305 prouvent l'intégrité) ; une vidéo doit commencer par une boîte `ftyp` ; la dernière configuration est ouverte avec la phrase. Résultat dans `JobStatus` (`last_verify_ms`, `verify_problem`) ; un échec met la tâche **en alerte** (nouveau `AlertKind::Verify`, donc webhook « backup », notification, Home Assistant).

## API (administrateurs)

- `POST /restore/open` `{ "job": "nas" }` ou `{ "target": BackupTargetConfig, "origin"?, "passphrase"? | "recovery_code"? }` → `{ "origin", "rustnvr", "created_ms", "configs": [{ "path", "at_ms", "bytes" }], "databases": [...], "cameras": [{ "id", "name", "days": [{ "day", "files", "bytes" }] }], "images": { "thumbnails", "timelapses" }, "has_passphrase" }`. 400 : phrase/clé fausse, rien trouvé.
- `POST /restore/config/inspect` `{ "path" }` → `BackupPreview` (existant) ; `POST /restore/config/apply` `{ "path", "files", "motion" }` → `BackupRestored`.
- `POST /restore/run` `{ "database": path|null, "videos": [{ "camera", "to"?, "from_day", "to_day" }], "images": bool, "protect": bool }` → 202 ; `GET /restore/status` ; `POST /restore/cancel` ; `POST /restore/close`.
- `POST /backups/jobs/{id}/verify` → `BackupsView`.
- `capabilities.restore`.

## Interface

Paramètres → Sauvegardes, bouton « Restaurer » par tâche et « Ouvrir une sauvegarde… » (formulaire de destination réutilisant les champs de l'éditeur, phrase ou clé de secours). Écran de la session : configuration (réutilise l'aperçu existant de `BackupSettings.tsx`), base (avertissement comptes + redémarrage), vidéos (cases par caméra, jours de/à, « vers »), images, « protéger », barre de progression, annuler. Dans la carte d'une tâche : « Vérifier maintenant », date et résultat de la dernière vérification.

## Tests (au moins)

- Moteur : `sample` + vérification qui détecte un fichier abîmé (octet inversé sur la destination) → `verify_problem`.
- Clé de secours seule → phrase retrouvée → configuration ouverte.
- Restauration bout à bout (`crates/rustnvr-app/tests/restore.rs`) : une tâche dossier sauvegarde un segment et la base ; le segment est supprimé localement ; `open` + `run` le remettent, octet pour octet, à sa place ; une période protégée existe ; `rustnvr.db.restore` est écrite et appliquée au démarrage suivant (un second `Nvr::start` sur le même dossier) avec l'ancienne gardée en `before-restore`.
- Fichier chiffré avec une clé précédente du manifeste : se restaure.

Docs (API_CONTRACT, FRONTEND, FONCTIONNALITES, CHANGELOG `## 2026.12.307 (fork, 2026-12-31)`, README en/fr), version 2026.12.307.
