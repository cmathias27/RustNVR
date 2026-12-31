# Sauvegarde intégrée, étape 2 : réception chez un autre RustNVR — plan

> Pour l'exécutant : TDD (test qui échoue d'abord), commits fréquents, compilation **une seule à la fois** avec `~/bin/cargo-doux` (nice 19, 1 job ; jamais deux cargo en parallèle, serveur partagé). Lire `AGENTS.md`.

**Spec :** [docs/superpowers/specs/2026-12-31-sauvegarde-design.md](../specs/2026-12-31-sauvegarde-design.md) §« Récepteur RustNVR ». Étape 1 faite (crate `rustnvr-backup`, `crates/rustnvr-app/src/nvr/backup_jobs.rs`, API `/backups`).

**But :** un RustNVR reçoit les sauvegardes d'autres RustNVR (plusieurs origines, qu'il ait ses caméras ou non) et montre leurs vidéos **en consultation seulement** (décidé par l'utilisateur) : caméras reçues dans la liste avec un badge « copie de <origine> », chronologie, lecture, export, miniatures, événements cherchables ; **pas** de direct, pas dans le mur ni l'accueil du direct, pas de MQTT/Home Assistant, **aucune notification**.

## Contraintes globales

- Règles d'AGENTS.md (pas d'`unwrap` hors tests, doc sur tout public, clippy `-D warnings`, i18n en+fr, docs en français, aucun secret dans un journal/une réponse).
- Branche `sauvegarde-etape1` (même PR #1, elle couvrira les 4 étapes).
- Aucun décodage. Les écritures disque hors runtime (`spawn_blocking`).
- CPU minimal côté récepteur : indexer un segment reçu = `rustnvr_recorder::scan::scan` (boîtes MP4, pas de décodage), comme la réconciliation de l'index.

## Décisions (prises, à appliquer)

1. **Appairage simplifié** : l'administrateur du récepteur crée une origine (`id` `[a-z0-9-]`, sans `_` ; nom affiché ; quota Go facultatif ; `min_keep_days` facultatif ; `max_keep_days` facultatif ; `show` = montrer les vidéos). Le serveur rend **une seule fois** un code `rnvr1.<origine>.<secret base64url 32 o>` ; il ne garde que le SHA-256 du secret (comme les jetons d'API). Pas d'échange de code : le code est le jeton de l'origine. « Nouveau code » remplace l'ancien.
2. **Réglages du récepteur** dans `vault.ui.toml` (nouvelle constante `MANAGED_VAULT_FILE`, ajoutée à `backup.rs::FILES`) : `enabled`, `dir` (défaut `<data_dir>/received`), `[[origins]]`. Écrit comme les autres `*.ui.toml` (scellé, 0600, atomique).
3. **Routes du récepteur** sous `/api/v1/vault/{origin}/…`, **hors** de l'authentification habituelle (ajoutées à `auth::public`), contrôlées par `Authorization: Bearer <code>` comparé en temps constant au hachage de l'origine ; 401 sinon, 404 si la réception est désactivée. Limite de corps : 64 Mo par fichier (segments ≤ quelques dizaines de Mo) ; flux écrit sur disque au fil de l'eau.
   - `GET list?prefix=` → `[{ "path", "bytes" }]`
   - `PUT file/{*path}` → écrit `.part` → fsync → renomme ; 507 si le quota serait dépassé.
   - `GET file/{*path}` → le fichier.
   - `DELETE file/{*path}` → supprime, **sauf** fichier de moins de `min_keep_days` (date dans le nom pour un segment, sinon date du fichier) : 202, gardé et noté dans `<dir>/<origine>/.deleted.jsonl` ; une tâche horaire supprime les notés devenus assez vieux. `max_keep_days` : la même tâche supprime ce qui est plus vieux, quoi que dise l'émetteur.
   - `GET free` → `{ "free_bytes" }` (quota restant, ou disque).
   - Chemins : mêmes règles que `rustnvr_backup::target::check_path`.
4. **Disposition sur le récepteur** : `<dir>/<origine>/…` exactement ce que l'émetteur envoie **sauf les vidéos**, rangées sous `<dir>/<origine>/videos/<origine>__<caméra>/<jour>/<fichier>` (identifiant de caméra reçue `<origine>__<caméra>`, ≤ 64 caractères, unique : une caméra locale ne s'appelle pas ainsi). `list`/`get`/`delete` traduisent dans les deux sens : l'émetteur ne voit que ses chemins.
5. **Côté émetteur** : nouvelle destination `BackupTargetConfig::Rustnvr { url, token: Option<Secret> }` (clé `token` déjà scellée), `RustnvrTarget` dans `rustnvr-backup` (reqwest 0.13 rustls, déjà au workspace ; PUT en flux depuis le `Body`). URL `https://` exigée, `http://` seulement vers une adresse privée (RFC 1918, 127/8, ::1, fc00::/7, 100.64/10) — avertissement dans l'interface. `offsite() = true`. Nouvelle méthode du trait `Target::media_in_clear() -> bool` (défaut `false`, `true` ici) : le moteur n'chiffre ni ne compresse alors vidéos et images (le récepteur doit les lire) ; configuration et base restent chiffrées par la clé maîtresse.
6. **Noms des caméras et événements** envoyés par l'émetteur (toutes destinations, utile aussi à la restauration) :
   - le manifeste gagne `cameras: [{ "id", "name" }]` (réécrit quand la liste change ; `Sources::camera_names()`) ;
   - nouvelle étape « événements » quand `contents.videos` : `events/<caméra>/<AAAA-MM-JJ>.jsonl` (un `DetectionEvent` JSON par ligne, `Sources::events_of_day(camera, day)`), envoyée pour aujourd'hui et hier à chaque passage léger, et pour les jours plus anciens au passage complet s'ils manquent au ledger ; encodage `Kind::Database` (compressé ; chiffré sauf `media_in_clear`).
7. **Côté récepteur, consultation** :
   - chaque origine `show` devient une destination d'API cachée `vault-<origine>` (racine `<dir>/<origine>/videos`), champ `DestinationInfo::received: bool` : jamais listée dans `/storage` ni dans les réglages de stockage, jamais soumise à la rétention de l'enregistreur ; indexée par `index.rs` (réconciliation + ajout à chaque PUT d'un segment) ;
   - caméras reçues ajoutées à `ApiState::set_cameras` : `CameraSource::received_from: Option<String>` (nom de l'origine), pas de flux, pas d'enregistrement, pas de détection, `edit: None` ; nom = nom envoyé (ou l'id) ; DTO `CameraDto.received_from` ; l'interface montre le badge `t('cameras.receivedFrom', { origin })` et les écarte du direct (accueil, mur, grille des caméras en direct) ;
   - événements : à chaque PUT d'un `events/…jsonl`, les événements de ce jour de la caméra reçue sont remplacés en base (nouvelles méthodes `Database::replace_received_events(camera, from_ms, to_ms, events)` ; vignette = chemin **absolu** du fichier reçu `images/thumbnails/<caméra>/<id>.jpg` s'il existe, `thumbnails.join(abs)` le rend tel quel) ; **jamais** publiés sur l'`EventBus` (donc ni webhooks, ni MQTT, ni WebSocket d'alerte) ;
   - les droits par caméra des comptes s'appliquent tels quels.
8. **API d'administration du récepteur** (admins) : `GET /vault` (réglages, origines avec octets utilisés et dernier envoi), `PUT /vault` (`enabled`, `dir`), `POST /vault/origins` → `{ origin, code }`, `PUT /vault/origins/{id}`, `POST /vault/origins/{id}/code` → nouveau code, `DELETE /vault/origins/{id}?files=true|false`. `capabilities.vault`.
9. **Interface** : Paramètres → Sauvegardes, section « Recevoir des sauvegardes » (activer, dossier, origines, code affiché une fois avec bouton copier) ; dans l'éditeur de tâche, type « Un autre RustNVR » (adresse, code). Clés i18n `vault.*`.

## Tâches

1. `rustnvr-backup` : `Target::media_in_clear`, encodage du moteur, `RustnvrTarget` (+ tests contre un petit serveur axum de test qui imite les routes), `BackupTargetConfig::Rustnvr` + `problems` (URL), étape événements + noms des caméras dans le manifeste (tests moteur avec `Sources` factice).
2. `rustnvr-core` / `rustnvr-storage` : `VaultConfig`, `MANAGED_VAULT_FILE` ; `replace_received_events` (+ test).
3. `rustnvr-api` : routes `vault` (fichier `vault.rs`) avec stockage `<dir>/<origine>` et traduction des chemins vidéo, contrôle du jeton, quota, `min_keep_days` + tombstones ; routes d'administration ; `DestinationInfo::received`, `CameraSource::received_from`, filtrage de `/storage` ; tests d'intégration.
4. `rustnvr-app` : `nvr/vault.rs` (réglages, tâche horaire de nettoyage, indexation des segments reçus, import des événements, caméras et destinations reçues publiées vers l'API), `Sources::camera_names`/`events_of_day` pour l'émetteur, `target_of` pour `Rustnvr`.
5. Interface + docs (API_CONTRACT, FRONTEND, FONCTIONNALITES, CHANGELOG « Non publiée » en tête d'une section 2026.12.306, README en/fr d'une ligne).
6. Test d'intégration **bout à bout** dans `crates/rustnvr-app/tests/vault.rs` : deux `Nvr` dans le même test ; le récepteur crée une origine, l'émetteur une tâche `rustnvr` instantanée ; un segment écrit chez l'émetteur apparaît dans `GET /cameras` du récepteur comme `maison__jardin` avec `received_from`, et dans `GET /cameras/maison__jardin/recordings` ; un mauvais jeton → 401 ; un jeton d'une origine ne lit pas l'autre.

## Points d'attention (relecture)

- Un jeton d'origine n'ouvre **que** `/vault/{son origine}/…` (jamais le reste de l'API, jamais une autre origine).
- Chemins `..`, absolus, `__` dans l'origine : refusés.
- Un PUT interrompu ne laisse qu'un `.part`, nettoyé par la tâche horaire (> 1 h).
- Aucun événement reçu ne part en notification ; aucune caméra reçue dans MQTT.
- Le récepteur sans caméras à lui fonctionne (rien n'exige une caméra locale).
