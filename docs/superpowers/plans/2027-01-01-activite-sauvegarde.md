# Activité de la sauvegarde — plan

> Exécution native (économie de tokens demandée). Spec : `docs/superpowers/specs/2027-01-01-activite-sauvegarde-design.md`.

**Goal:** onglet « Activité » (fichier en cours, vitesse, derniers envois, messages rclone) + rubrique « Sauvegarde » (3 dernières) dans la cloche.

## Global Constraints
- Compiler avec `~/bin/cargo-doux`, un seul cargo à la fois ; tests complets sur la CI.
- Aucun coût sans lecteur : rien de poussé par WebSocket, lecture à la demande.
- Textes via i18n (toutes les langues de `web/src/locales`) ; docs en français.
- Journal en mémoire : 200 entrées par tâche, 200 lignes rclone.

## Review Focus
- Tâche arrêtée ou supprimée pendant un envoi : plus de « en cours » fantôme (current effacé en fin d'envoi, y compris en erreur).
- `since` plus grand que le dernier `seq` (redémarrage serveur) : le client repart de zéro.
- Ligne rclone contenant un secret (token, password) : masquée.
- Non-administrateur : 403, la cloche ne demande rien.
- Onglet caché ou page en arrière-plan : aucune requête.

## Task 1 — moteur : `rustnvr-backup/src/activity.rs`
- `Activity` (Mutex interne) : `push(kind, item: Item, bytes, ms, message)`, `begin(item, total) -> Progress`, `snapshot(since) -> (Option<Current>, Vec<Entry>, last_seq)`.
- `Item { what: "video"|"image"|"events"|"database"|"config", camera: Option<String>, name: String }`.
- `Entry { seq, at_ms, kind: "sent"|"failed"|"pass_start"|"pass_end", item: Option<Item>, bytes, ms, rate_bps, message }`.
- `Current { item, done_bytes, total_bytes, rate_bps, started_ms }` ; vitesse sur fenêtre de 5 s.
- `Progress` : relais de `Body` qui compte les octets ; `Drop` efface `current`.
- Tests unitaires : anneau borné à 200, `since` filtre, vitesse, current effacé au drop.
- Brancher : `send_file(..., activity: &Activity, item: Item)` ; entrées sent/failed dans `send_file` ; pass_start / pass_end (avec erreur) dans `Job::pass` ; config envoyée via `put` direct → entrée aussi. `JobHandle::activity() -> Arc<Activity>`.

## Task 2 — rclone : journal
- `rcd` : `--log-level INFO --stats 30s --stats-one-line`, stderr en pipe, tâche qui lit les lignes, enlève l'horodatage, masque `token|password|secret|pass=`, tronque à 300, garde 200 lignes avec `seq`.
- `Rclone::log_since(seq) -> (Vec<(seq, at_ms, level, text)>, last)`.

## Task 3 — API
- `GET /api/v1/backups/activity?since=<n>&rclone_since=<m>` (admin) → `BackupActivityView { jobs: [{id, name, running, current, entries, last_seq}], rclone: [...], rclone_last }`.
- Trait `Control::backup_activity(since, rclone_since)` ; impl dans l'app ; API_CONTRACT.md.

## Task 4 — interface
- `web/src/lib/activity.ts` (pur, testé par `node --test`) : fusion des entrées reçues (reset si `last_seq` recule), libellé d'un `Item`, 3 dernières toutes tâches confondues.
- `components/backup/ActivityPanel.tsx` + onglet `activity` dans `BackupPage` ; interrogation 1,5 s si onglet affiché et `document.visibilityState === 'visible'`.
- Cloche (`Topbar.Notifications`) : rubrique « Sauvegarde » (admin + `capabilities.backup_jobs`), lecture à l'ouverture.
- i18n toutes langues ; FONCTIONNALITES.md, CHANGELOG, version 2027.1.106.

## Task 5 — livraison
- `cargo-doux clippy`/tests ciblés backup, `npm test`, `npx tsc --noEmit` ; PR → perso ; relecture opus ; CI verte → fusion + release.
