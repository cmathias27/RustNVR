# Sauvegarde intégrée, étape 1 : moteur, dossier et S3 — plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** des tâches de sauvegarde (configuration, base, vidéos, images) vers
un dossier (disque/partage) ou un seau S3, chiffrées et compressées au
choix, en mode instantané ou programmé, qui suivent la chronologie du
serveur ou gardent plus longtemps, avec garde-fous, état, alertes et
indicateur 3-2-1, réglables dans Paramètres → Sauvegarde.

**Architecture:** nouveau crate `rustnvr-backup` (dépend seulement de
`rustnvr-core`) : format des fichiers (chiffrement par morceaux, zstd), trait
`Target` (dossier, S3 par `object_store`), traits `Ledger` et `Sources`
fournis par l'application, moteur par tâche. `rustnvr-app` l'assemble
(`src/nvr/backup_jobs.rs`), `rustnvr-storage` garde l'état d'envoi (SQLite),
`rustnvr-api` expose `/api/v1/backups/…`, `web/` la page.

**Tech Stack:** Rust 2024, Tokio, `ring` (ChaCha20-Poly1305, SHA-256),
`argon2` 0.6, `zstd`, `object_store` 0.14 (`aws`), SQLx/SQLite, Axum, React/TS.

**Spec:** [docs/superpowers/specs/2026-12-31-sauvegarde-design.md](../specs/2026-12-31-sauvegarde-design.md)

## Global Constraints

- Branche `sauvegarde-etape1` partie de `perso` ; PR vers `perso` sur `cmathias27/RustNVR`.
- `unsafe_code = "forbid"`, doc sur tout élément public, pas d'`unwrap()` hors tests, clippy `-D warnings`.
- Code, commentaires, journaux en anglais ; messages renvoyés à l'interface en français (comme `autobackup.rs`) ; documents en français ; README en/fr.
- Jamais de secret (phrase, clé maîtresse, clé S3) dans un journal, un `Debug`, une réponse d'API, un test ou une fixture ; URL journalisées `hôte:port` seulement.
- Travail bloquant hors du runtime : un fil OS dédié par tâche (`bkp-<job>`, priorité `nice` +10 via `rustix`), `spawn_blocking` pour les listes de dossiers.
- Aucun décodage/réencodage vidéo. L'enregistrement n'attend jamais la sauvegarde (files bornées, `try_send`).
- Interface : `types/api.ts` ↔ `dto.rs`/`control.rs` ↔ API_CONTRACT.md ; tout texte en clé i18n (`en.json` + `fr.json`) ; `Unavailable` si `capabilities.backup_jobs` est faux ; `disabledReason` sur tout bouton désactivé.
- Migration SQL en LF. Version par `rustnvr_core::release_version()`.
- Valeurs fixées par la conception : morceaux de 64 Kio ; zstd niveau 3 ; garde-fou 10 % ; alerte après 24 h sans succès (défaut) ; 30 configurations et 14 bases gardées (défaut) ; base une fois par 24 h (défaut).

## Review Focus

1. **Disque source non monté, vide ou mort** : aucune suppression sur la sauvegarde, rien d'écrit dans un point de montage vide → tests Task 6 `no_delete_when_source_unhealthy`, Task 2 `folder_refuses_unavailable_destination`.
2. **Destination coupée des heures puis revenue** : rien n'est marqué envoyé sur un échec, le rattrapage renvoie sans doublon, envoi multipart S3 abandonné proprement → Task 5 `failed_put_leaves_ledger_untouched`, Task 2 `object_target_multipart_roundtrip`.
3. **Rétention locale baissée d'un coup (30 → 1 jour) ou horloge fausse** : la vague de suppressions est bloquée par le garde-fou, alerte, bouton de confirmation → Task 6 `mass_delete_is_blocked_then_confirmed`.
4. **Secrets** : clé S3, phrase, clé maîtresse absentes des vues d'API et des `Debug` → Task 3 `debug_hides_secrets`, Task 8 `job_view_has_no_secret`.
5. **Caméra qui n'enregistre que vers une file S3/SFTP** : signalée « non sauvegardable » au lieu d'être ignorée en silence → Task 7 `outbox_only_camera_is_reported`.

---

### Task 1: Crate `rustnvr-backup` et format des fichiers

**Files:**
- Create: `crates/rustnvr-backup/Cargo.toml`, `crates/rustnvr-backup/src/lib.rs`, `crates/rustnvr-backup/src/blob.rs`, `crates/rustnvr-backup/src/key.rs`
- Modify: `Cargo.toml` (members), `crates/rustnvr-core/src/sealed.rs` (`SECRET_KEYS` + `"master_key"`, taille 7)

**Interfaces:**
- Produces (`key.rs`) :
  - `pub struct MasterKey([u8; 32])` — `Debug` affiche `MasterKey(•••)` ; `Clone`.
  - `MasterKey::generate() -> Result<MasterKey, BlobError>` (`ring::rand::SystemRandom`).
  - `MasterKey::to_text(&self) -> String` / `MasterKey::from_text(&str) -> Result<MasterKey, BlobError>` : base64 standard, pour le fichier de réglages.
  - `MasterKey::recovery_code(&self) -> String` : base32 RFC 4648 sans `=`, des 32 octets + 2 premiers octets de SHA-256(clé), en groupes de 4 séparés par `-`.
  - `MasterKey::from_recovery_code(&str) -> Result<MasterKey, BlobError>` : insensible à la casse, espaces et `-` ignorés, somme de contrôle vérifiée (`BlobError::BadRecoveryCode`).
  - `pub struct WrappedKey { pub salt: String, pub nonce: String, pub data: String }` (serde, base64) ; `MasterKey::wrap(&self, passphrase: &str) -> Result<WrappedKey, BlobError>` (Argon2id `Argon2::default()`, sel 16 o, ChaCha20-Poly1305, AAD `b"RUSTNVR-KEY1"`) ; `WrappedKey::unwrap(&self, passphrase: &str) -> Result<MasterKey, BlobError>` (`BlobError::WrongPassphrase`).
- Produces (`blob.rs`) :
  - `pub struct Encoding { pub compress: bool, pub key: Option<MasterKey> }` ; `Encoding::suffix(&self) -> &'static str` → `""`, `".zst"`, `".rnvr"`, `".zst.rnvr"`.
  - `pub struct BlobWriter<W: Write>` : `BlobWriter::new(inner: W, enc: &Encoding) -> Result<Self, BlobError>`, `impl Write`, `finish(self) -> io::Result<W>`.
  - `pub fn decode<R: Read, W: Write>(input: R, output: W, enc: &Encoding) -> Result<u64, BlobError>` (octets écrits).
  - `pub enum BlobError { WrongPassphrase, BadRecoveryCode, NotABlob, Damaged, Crypto, Io(io::Error) }` avec `Display` en français.

Format chiffré (à suivre exactement) :

```
en-tête 24 o : b"RUSTNVR-BLOB1\n\0\0" (16) | flags u8 (bit 0 = zstd à l'intérieur) | préfixe de nonce aléatoire 7 o
puis morceaux : chiffré(≤ 65 536 o de clair) + tag 16 o
nonce d'un morceau = préfixe(7) | compteur u32 big-endian | 1 si dernier morceau sinon 0
AAD de chaque morceau = l'en-tête (24 o)
le dernier morceau a toujours le drapeau 1 (éventuellement vide) ; un fichier sans lui est « Damaged »
```

Compression : `zstd::stream::write::Encoder` niveau 3 en amont du chiffrement ; sans clé, fichier zstd brut.

- [ ] **Step 1: Tests (dans `blob.rs` / `key.rs`)**

```rust
#[test] fn roundtrip_every_encoding() // 4 encodages × tailles 0, 1, 65_536, 65_537, 300_000 : decode(encode(x)) == x
#[test] fn truncated_blob_is_refused() // enlever le dernier morceau (65_536+16 o) d'un fichier de 2 morceaux → Err(Damaged)
#[test] fn tampered_byte_is_refused() // un octet inversé au milieu → Err(Damaged)
#[test] fn wrong_key_is_refused() // autre MasterKey → Err(Damaged)
#[test] fn not_a_blob() // b"hello" décodé avec clé → Err(NotABlob)
#[test] fn suffixes() // assert_eq!(Encoding{compress:true,key:Some(k)}.suffix(), ".zst.rnvr") etc.
#[test] fn recovery_code_roundtrip_and_typo() // from_recovery_code(code.to_lowercase()) == clé ; un caractère changé → Err(BadRecoveryCode)
#[test] fn wrap_unwrap() // unwrap("bonne phrase") == clé ; unwrap("autre phrase") → Err(WrongPassphrase)
#[test] fn debug_hides_key() // !format!("{k:?}").contains(&k.to_text())
```

- [ ] **Step 2:** `cargo test -p rustnvr-backup` → échec (rien d'écrit).
- [ ] **Step 3:** Écrire le crate (deps : `rustnvr-core`, `ring` 0.17, `argon2` 0.6, `zstd` 0.13, `base64`, `serde`, `thiserror` si déjà au workspace ; `[lints] workspace = true`).
- [ ] **Step 4:** `cargo test -p rustnvr-backup` → PASS ; `cargo clippy -p rustnvr-backup --all-targets -- -D warnings` propre.
- [ ] **Step 5:** Commit `Backup: rustnvr-backup crate, encrypted and compressed file format`.

---

### Task 2: Destinations `Target` : dossier et stockage objet (S3)

**Files:**
- Create: `crates/rustnvr-backup/src/target.rs`, `src/folder.rs`, `src/object.rs`
- Modify: `crates/rustnvr-backup/Cargo.toml` (`object_store` 0.14.2 `aws`, `tokio`, `bytes`, `futures`)

**Interfaces:**
- Produces (`target.rs`) :
  - `pub type Body = tokio::sync::mpsc::Receiver<io::Result<bytes::Bytes>>;`
  - `pub struct RemoteEntry { pub path: String, pub bytes: u64 }`
  - `pub enum TargetErrorKind { Unavailable, NotFound, Other }` ; `pub struct TargetError { pub kind: TargetErrorKind, pub message: String }` (message en français, sans secret).
  - ```rust
    pub trait Target: Send + Sync {
        fn list(&self, prefix: &str) -> BoxFuture<'_, Result<Vec<RemoteEntry>, TargetError>>;
        fn put(&self, path: &str, body: Body) -> BoxFuture<'_, Result<u64, TargetError>>;
        fn get(&self, path: &str) -> BoxFuture<'_, Result<Body, TargetError>>;
        fn delete(&self, path: &str) -> BoxFuture<'_, Result<(), TargetError>>; // absent = Ok
        fn free_bytes(&self) -> BoxFuture<'_, Option<u64>>;
        fn describe(&self) -> String; // « dossier /mnt/nas/… », « S3 bucket/prefix » : jamais de clé
        fn offsite(&self) -> bool; // dossier : false, S3 : true (3-2-1)
    }
    ```
    Chemins relatifs `/`-séparés, sans `..` ni `/` initial (`put` les refuse : `Other`).
- Produces (`folder.rs`) : `pub struct FolderTarget` ; `FolderTarget::new(root: PathBuf, check: Arc<dyn Fn() -> Option<String> + Send + Sync>) -> Self`. `check` renvoie la raison d'indisponibilité (l'appli y passe `Destination::problem`) : appelée avant chaque `put`/`delete`/`list`, `Some` → `Unavailable` sans rien écrire. Écriture `<root>/<path>.part` (0600) → `fsync` → `rename` ; dossiers créés ; `list` ignore `.part` ; I/O dans `spawn_blocking` (corps lu par `blocking_recv`). `free_bytes` par `rustix::fs::statvfs`.
- Produces (`object.rs`) : `pub struct ObjectTarget` ; `ObjectTarget::new(store: Arc<dyn ObjectStore>, prefix: String, offsite: bool) -> Self` ; `ObjectTarget::s3(s: &S3Settings) -> Result<Self, TargetError>` où `pub struct S3Settings { pub endpoint: Option<String>, pub region: String, pub bucket: String, pub prefix: String, pub access_key_id: String, pub secret_access_key: rustnvr_core::Secret }` (mêmes règles que `rustnvr-remote/src/s3.rs` : HTTP seulement si l'endpoint commence par `http://`). `put` : tamponne jusqu'à 10 Mio ; fini avant → un seul `put` ; sinon `put_multipart` + `WriteMultipart` parts de 10 Mio, `abort()` sur erreur du corps ou du réseau. `free_bytes` → `None`.

- [ ] **Step 1: Tests**

```rust
#[tokio::test] async fn folder_put_list_get_delete() // put "a/b/c.mp4" 3 o → list("a/") == [RemoteEntry{path:"a/b/c.mp4",bytes:3}] ; get renvoie les 3 o ; delete puis list vide ; delete d'un absent → Ok
#[tokio::test] async fn folder_part_not_listed() // un fichier "x.mp4.part" créé à la main n'apparaît pas
#[tokio::test] async fn folder_refuses_unavailable_destination() // check renvoie Some("non monté") → put Err(kind Unavailable), aucun fichier créé sous root
#[tokio::test] async fn folder_body_error_leaves_nothing() // corps qui envoie Err au 2e morceau → Err, ni fichier final ni .part restant
#[tokio::test] async fn rejects_escaping_paths() // put("../x") et put("/x") → Err
#[tokio::test] async fn object_target_small_and_multipart_roundtrip() // InMemory : 3 o puis 25 Mio → get == données, list correct
```

- [ ] **Step 2:** `cargo test -p rustnvr-backup target` → échec.
- [ ] **Step 3:** Implémenter.
- [ ] **Step 4:** `cargo test -p rustnvr-backup` → PASS.
- [ ] **Step 5:** Commit `Backup: folder and S3 targets`.

---

### Task 3: Réglages des tâches (`backups.ui.toml`)

**Files:**
- Modify: `crates/rustnvr-core/src/config.rs` (nouveaux types après `AutoBackupConfig`, constante `MANAGED_BACKUP_JOBS_FILE = "backups.ui.toml"`)
- Modify: `crates/rustnvr-app/src/backup.rs` (`FILES` passe à 11 entrées, `MANAGED_BACKUP_JOBS_FILE` à la fin)

**Interfaces (Produces, tous `Debug, Clone, PartialEq, Deserialize, Serialize`, `deny_unknown_fields`) :**

```rust
pub struct BackupJobsConfig {
    pub origin: String,                 // [a-z0-9_-], défaut : nom d'hôte nettoyé, sinon "rustnvr"
    pub passphrase: Option<String>,     // scellée par sealed (clé "passphrase")
    pub master_key: Option<String>,     // MasterKey::to_text, scellée (clé "master_key")
    pub jobs: Vec<BackupJob>,
}
pub struct BackupJob {
    pub id: String, pub name: String, pub enabled: bool,
    pub target: BackupTargetConfig,
    pub contents: BackupContents,
    pub cameras: Option<Vec<String>>,   // None : toutes
    pub only_events: bool,              // vidéos : seulement les segments qui recouvrent un événement
    pub mode: BackupMode,
    pub schedule: Option<BackupSchedule>, // exigé si mode = Scheduled
    pub retention: BackupRetention,
    pub max_size_gb: Option<u32>,
    pub compression: Compression,
    pub encrypt: bool,                  // défaut true ; false refusé pour S3
    pub max_kbps: Option<u32>,          // débit maximal (kilo-octets/s)
    pub keep_configs: u32,              // défaut 30, 1..=365
    pub config_every_days: Option<u32>, // None : à chaque changement ; Some(n) : au plus une tous les n jours (1..=30), même sans changement
    pub keep_databases: u32,            // défaut 14, 1..=365
    pub database_every_hours: u32,      // défaut 24, 1..=168
    pub alert_after_hours: u32,         // défaut 24, 1..=720
    pub legacy: bool,                   // tâche reprise de backup.ui.toml (dossier .rustnvr-backups, noms anciens)
}
#[serde(tag = "type", rename_all = "lowercase")]
pub enum BackupTargetConfig { Folder { destination: String }, S3(S3Config) }
pub struct BackupContents { pub config: bool, pub database: bool, pub videos: bool, pub images: bool }
#[serde(rename_all = "lowercase")] pub enum BackupMode { Instant, Scheduled }
pub struct BackupSchedule { pub days: Vec<u8> /* 1 = lundi … 7 = dimanche */, pub start_hour: u8, pub end_hour: u8 /* 0..=23 ; end <= start : passe minuit */ }
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum BackupRetention { Follow, Days { days: u32 /* 1..=3650 */ }, Forever }
#[serde(rename_all = "lowercase")] pub enum Compression { Off, Auto, Strong }
impl BackupJobsConfig { pub fn problems(&self) -> Vec<String> } // français
```

`problems` refuse : id hors `[a-z0-9_-]` ou en double, `origin` invalide, nom vide ou > 60 caractères, `Scheduled` sans `schedule` ou jours vides / hors 1..=7 / heures > 23, bornes ci-dessus, S3 avec `encrypt = false`, S3 incomplet (règles de `RemoteConfig::problems`), aucune case de contenu, `passphrase` absente ou < 8 caractères alors qu'une tâche activée chiffre ou contient la configuration.

- [ ] **Step 1: Tests (module de tests de `config.rs`)**

```rust
#[test] fn backup_jobs_parse_with_defaults() // TOML minimal d'une tâche folder → encrypt true, keep_configs 30, keep_databases 14, database_every_hours 24, alert_after_hours 24, compression Auto
#[test] fn backup_jobs_problems() // chaque cas refusé ci-dessus donne au moins un problème ; une config valide n'en donne aucun
#[test] fn debug_hides_secrets() // Debug d'une tâche S3 ne contient pas la clé secrète (Secret masque déjà)
#[test] fn master_key_is_sealed() // sealed::seal_text sur un fichier avec master_key = "…" le chiffre (1 valeur)
```

- [ ] **Step 2:** `cargo test -p rustnvr-core backup_jobs` → échec.
- [ ] **Step 3:** Implémenter ; ajouter le fichier à `backup.rs::FILES` (mettre à jour le test de `crates/rustnvr-app/tests/backup.rs` s'il compte les fichiers).
- [ ] **Step 4:** `cargo test -p rustnvr-core && cargo test -p rustnvr-app --test backup` → PASS.
- [ ] **Step 5:** Commit `Backup: settings of the backup jobs`.

---

### Task 4: La rétention annonce ce qu'elle supprime ; état d'envoi en base

**Files:**
- Modify: `crates/rustnvr-recorder/src/retention.rs` (`RetentionReport` + `pub removed: Vec<PathBuf>`, rempli par `free_space` et `enforce_dirs`)
- Modify: `crates/rustnvr-core/src/events.rs` (variante `NvrEvent::SegmentsDeleted { destination: String, paths: Vec<PathBuf> }`, doc : « supprimés par la rétention ou la réserve d'espace libre ») et le `match` de `crates/rustnvr-api/src/ws.rs:192` / MQTT / webhooks (ignorée)
- Modify: `crates/rustnvr-app/src/nvr.rs` (`run_retention` ×2 et la réserve d'espace ~l.3011 publient l'événement si `removed` n'est pas vide)
- Create: `crates/rustnvr-storage/migrations/0019_backup.sql`
- Modify: `crates/rustnvr-storage/src/lib.rs` (méthodes ci-dessous)

```sql
-- What each backup job has sent, and the deletions it still has to make.
CREATE TABLE backup_files (
    job TEXT NOT NULL, path TEXT NOT NULL, bytes INTEGER NOT NULL,
    start_ms INTEGER, sent_ms INTEGER NOT NULL,
    PRIMARY KEY (job, path)) WITHOUT ROWID;
CREATE TABLE backup_pending_deletes (
    job TEXT NOT NULL, path TEXT NOT NULL, since_ms INTEGER NOT NULL,
    PRIMARY KEY (job, path)) WITHOUT ROWID;
```

**Interfaces (Produces, `impl Database`, toutes `async … -> Result<_, DbError>`) :**
`backup_mark_sent(job, path, bytes: u64, start_ms: Option<i64>, sent_ms: i64)` (upsert) ·
`backup_sent_under(job, prefix) -> HashMap<String, u64>` (chemin → octets, `path LIKE prefix || '%'`) ·
`backup_sent_before(job, prefix, before_ms) -> Vec<String>` (start_ms < before_ms, plus anciens d'abord) ·
`backup_sent_oldest(job, prefix, limit) -> Vec<(String, u64)>` ·
`backup_totals(job, prefix) -> (u64 /*fichiers*/, u64 /*octets*/)` ·
`backup_add_deletes(job, paths: &[String], since_ms)` (seulement les chemins présents dans `backup_files`) ·
`backup_pending_deletes(job, limit) -> Vec<String>` ·
`backup_deleted(job, path)` (retire des deux tables) ·
`backup_forget_job(job)` ·
`snapshot_to(path: &Path)` (`VACUUM INTO`, refuse un fichier existant).

- [ ] **Step 1: Tests**

```rust
// retention.rs
#[test] fn report_lists_removed_paths() // enforce par âge : report.removed contient exactement les chemins supprimés ; le segment protégé n'y est pas
// storage
#[tokio::test] async fn backup_ledger() // mark_sent ×3, sent_under("videos/a/") == 2 entrées, sent_before trié, add_deletes ignore un chemin inconnu, deleted retire des deux tables, totals juste
#[tokio::test] async fn snapshot_to_writes_a_readable_copy() // ouvrir la copie avec Database::open sur un autre dossier → même nombre d'événements
```

- [ ] **Step 2:** `cargo test -p rustnvr-recorder report_lists && cargo test -p rustnvr-storage backup` → échec.
- [ ] **Step 3:** Implémenter.
- [ ] **Step 4:** Mêmes commandes → PASS ; `cargo build -p rustnvr-app`.
- [ ] **Step 5:** Commit `Retention reports what it deletes; backup ledger in the database`.

---

### Task 5: Moteur : envoi d'un fichier

**Files:**
- Create: `crates/rustnvr-backup/src/engine/mod.rs`, `src/engine/send.rs`, `src/engine/rate.rs`, `src/engine/paths.rs`, `src/ledger.rs`, `src/sources.rs`

**Interfaces:**
- Produces (`ledger.rs`) : `pub trait Ledger: Send + Sync` avec les méthodes de Task 4 (mêmes noms sans le préfixe `backup_`, `job` implicite : l'appli fournit un `Ledger` par tâche), en `BoxFuture<'_, Result<_, String>>`. `pub struct MemoryLedger` (tests, `Default`).
- Produces (`sources.rs`) :
  ```rust
  pub struct CameraSource { pub camera: String, pub destination: String, pub root: PathBuf /* <root>/<camera> est le dossier */, pub problem: Option<String> }
  pub trait Sources: Send + Sync {
      fn cameras(&self) -> BoxFuture<'_, Vec<CameraSource>>;          // une source par caméra (spec : première destination non distante)
      fn unbackable(&self) -> BoxFuture<'_, Vec<String>>;             // caméras dont toutes les destinations sont des files d'envoi
      fn config_backup(&self) -> BoxFuture<'_, Result<(Vec<u8> /* .rnvrbak */, [u8; 32] /* SHA-256 du contenu clair */), String>>;
      fn database_snapshot(&self, to: PathBuf) -> BoxFuture<'_, Result<(), String>>;
      fn image_roots(&self) -> Vec<(String /* "thumbnails" | "timelapses" */, PathBuf)>;
      fn events_overlap(&self, camera: &str, start_ms: i64, end_ms: i64) -> BoxFuture<'_, bool>; // only_events
      fn scratch_dir(&self) -> PathBuf;                                // <data_dir>/backup-tmp
  }
  ```
- Produces (`paths.rs`) : `pub fn video_path(camera: &str, day: &str, file: &str, enc: &Encoding) -> String` → `videos/<camera>/<day>/<file><suffix>` ; `image_path(kind, rel, enc)` → `images/<kind>/<rel><suffix>` ; `config_path(stamp)` → `config/rustnvr-config-<stamp>.rnvrbak` ; `database_path(stamp, enc)` → `db/rustnvr-db-<stamp>.sqlite<suffix>` ; préfixe d'origine ajouté par `fn with_origin(origin, rel) -> String` (`<origin>/<rel>`). `pub fn parse_video_path(rel) -> Option<(camera, day, file, start_ms)>`.
- Produces (`rate.rs`) : `pub struct RateLimit` ; `RateLimit::new(bytes_per_sec: Option<u64>)` ; `fn wait_for(&self, n: u64) -> Duration` (seau à jetons, rafale = 1 s de débit ; `None` → zéro).
- Produces (`send.rs`) :
  - `pub struct Worker` : fil OS `bkp-<job>` (`nice` +10 par `rustix::process::setpriority_process(None, 10)` sur le fil, échec ignoré avec un `debug!`) qui lit un fichier, l'encode avec `BlobWriter` et pousse des `Bytes` de 256 Kio dans un `mpsc::channel(4)` ; dort `RateLimit::wait_for` entre deux morceaux.
  - `Worker::spawn(job: &str, rate: Arc<RateLimit>) -> io::Result<Worker>` ; `Worker::encode(&self, local: PathBuf, enc: Encoding) -> Body`.
  - `pub async fn send_file(target: &dyn Target, ledger: &dyn Ledger, worker: &Worker, local: &Path, remote: &str, enc: &Encoding, start_ms: Option<i64>) -> Result<SendOutcome, TargetError>` ; `pub enum SendOutcome { Sent(u64), AlreadyThere }`. Saute si le ledger connaît `remote` avec la même taille **locale** (on stocke la taille locale, pas la taille encodée) ; marque envoyé **seulement** après un `put` réussi.

- [ ] **Step 1: Tests**

```rust
#[tokio::test] async fn sends_then_skips() // 1er appel Sent, ledger marqué ; 2e appel AlreadyThere sans put (Target factice qui compte les put)
#[tokio::test] async fn failed_put_leaves_ledger_untouched() // Target factice dont put échoue → Err, ledger vide ; nouvel essai après réparation → Sent
#[tokio::test] async fn sent_file_decodes_to_original() // FolderTarget + Encoding{compress:true,key:Some} → decode du fichier distant == fichier local
#[test] fn rate_limit_waits() // 1000 o/s : wait_for(1000) ≈ 0 puis wait_for(1000) ≈ 1 s (tolérance 50 ms)
#[test] fn paths_roundtrip() // parse_video_path(video_path("jardin","2026-12-31","20261231T101500.000Z.mp4",&enc)) == Some(("jardin","2026-12-31",…, start_ms attendu))
```

- [ ] **Step 2:** `cargo test -p rustnvr-backup engine` → échec.
- [ ] **Step 3:** Implémenter.
- [ ] **Step 4:** `cargo test -p rustnvr-backup` → PASS.
- [ ] **Step 5:** Commit `Backup engine: send one file (worker thread, rate limit, ledger)`.

---

### Task 6: Moteur : passages, modes, conservation, garde-fous, état

**Files:**
- Create: `crates/rustnvr-backup/src/engine/job.rs`, `src/engine/plan.rs`, `src/engine/guard.rs`, `src/status.rs`

**Interfaces:**
- Produces (`status.rs`) :
  ```rust
  #[derive(Clone, Debug, Default, Serialize)]
  pub struct JobStatus {
      pub running: bool, pub last_pass_ms: Option<i64>, pub last_success_ms: Option<i64>,
      pub last_error: Option<String>, pub pending_files: u64, pub pending_bytes: u64,
      pub oldest_pending_ms: Option<i64>, pub sent_files: u64, pub sent_bytes: u64,
      pub rate_bps: u64, pub remote_files: u64, pub remote_bytes: u64, pub free_bytes: Option<u64>,
      pub deletes_blocked: Option<String>, pub unbackable: Vec<String>, pub next_pass_ms: Option<i64>,
  }
  ```
- Produces (`job.rs`) :
  - `pub struct JobSpec { pub id: String, pub origin: String, pub config: BackupJob, pub key: Option<MasterKey>, pub passphrase: Option<String> }`
  - `pub struct JobHandle` : `JobHandle::spawn(spec: JobSpec, target: Arc<dyn Target>, ledger: Arc<dyn Ledger>, sources: Arc<dyn Sources>, cancel: CancellationToken) -> io::Result<JobHandle>` ;
    `offer_segment(&self, camera: &str, path: PathBuf) -> bool` (`try_send`, file de 256) ;
    `retention_deleted(&self, destination: &str, paths: Vec<PathBuf>)` (ne garde que ceux de la source de la caméra, si `retention = Follow`, convertis en chemins distants, `Ledger::add_deletes`) ;
    `run_now(&self)` (passage immédiat, même hors plage) ; `confirm_deletes(&self)` (lève le blocage pour le prochain passage) ;
    `status(&self) -> watch::Receiver<JobStatus>`.
- Produces (`guard.rs`) : `pub fn allowed_deletes(pending: &[String], remote_per_camera: &HashMap<String, u64>, sources: &[CameraSource], confirmed: bool) -> Result<Vec<String>, String>`.
- Produces (`plan.rs`) : `pub fn in_window(s: &BackupSchedule, now: jiff::Zoned) -> bool` ; `pub fn next_window_start(s, now) -> jiff::Zoned`.

Comportement d'un passage (`job.rs`), dans l'ordre, s'arrêtant à `cancel` ou à la fin de la plage (programmé) :
1. Manifeste `<origin>/rustnvr-backup.json` `{ "format": 1, "origin", "rustnvr", "created_ms", "key": WrappedKey | null }` écrit s'il manque ou si la phrase a changé (réenveloppe la même clé).
2. Configuration (si cochée) : `config_backup()` ; avec `config_every_days = None`, envoyée si l'empreinte diffère de la dernière envoyée (empreinte gardée dans `scratch_dir/<job>.config-hash`) ; avec `Some(n)`, envoyée quand la plus récente de `config/` (ledger) a n jours (une heure de marge, comme `autobackup::EARLY_MS`). Puis ne garder que `keep_configs` fichiers `config/` (les plus anciens supprimés, ledger mis à jour). Tâche `legacy` : écrit à la racine du dossier dans `.rustnvr-backups/rustnvr-config-AAAAMMJJ-HHMMSS.rnvrbak` (sans origine ni sous-dossier `config/`, exactement les noms d'avant).
3. Base (si cochée et `database_every_hours` écoulées depuis la dernière) : `database_snapshot(scratch/<stamp>.sqlite)` → envoi → fichier temporaire supprimé ; garder `keep_databases`.
4. Vidéos (si cochées) : pour chaque `CameraSource` sans `problem`, liste des segments (`spawn_blocking`, dossiers dont le nom commence par `.` ignorés, `.part` ignorés), jour par jour **du plus récent au plus ancien** ; `only_events` filtre par `events_overlap` ; `send_file` pour ceux absents du ledger (`sent_under` chargé par jour). En mode instantané, les segments offerts passent avant ce rattrapage, qui n'a lieu qu'au démarrage, après une erreur réparée et une fois par jour.
5. Images (si cochées) : `image_roots()` parcourues de la même façon (toutes les 5 min en instantané).
6. Suppressions : `Follow` → `pending_deletes` ; `Days{days}` → `sent_before("videos/", now - days)` + images de plus de `days` ; `max_size_gb` → plus anciens jusqu'à la taille ; le tout passé à `allowed_deletes` puis `Target::delete` + `Ledger::deleted`. `Forever` : seulement `max_size_gb`.
7. Statut mis à jour (`totals`, `free_bytes`, erreurs sans secret). Une erreur `Unavailable` arrête le passage et réessaie avec un délai doublé de 1 à 30 min.

Règles de `allowed_deletes` : `Err` si la caméra d'un chemin a une source avec `problem`, ou n'a **aucun** segment local, ou si les suppressions d'une caméra dépassent 10 % de `remote_per_camera[camera]` (sauf `confirmed`) ; les chemins non vidéo (config/db/images) suivent seulement la règle des 10 % de leur préfixe.

- [ ] **Step 1: Tests (`MemoryLedger`, `FolderTarget` dans un tempdir, `Sources` factice)**

```rust
#[tokio::test] async fn instant_segment_is_sent() // offer_segment → fichier présent sous <origin>/videos/… en moins de 5 s
#[tokio::test] async fn catch_up_sends_missing_newest_first() // 3 jours de segments, Target qui note l'ordre → jour le plus récent d'abord
#[tokio::test] async fn follow_deletes_only_retention_removed() // retention_deleted([a]) → a supprimé ; b absent localement mais non annoncé → gardé
#[tokio::test] async fn no_delete_when_source_unhealthy() // source.problem = Some(..) → aucune suppression, deletes_blocked == None, pending conservé
#[tokio::test] async fn mass_delete_is_blocked_then_confirmed() // 20 distants, 5 annoncés → Blocked (25 % > 10 %), status.deletes_blocked Some ; confirm_deletes → supprimés
#[tokio::test] async fn days_retention_on_backup() // Days{2} : segment de 3 jours supprimé de la sauvegarde, celui d'hier gardé
#[tokio::test] async fn scheduled_waits_for_window() // in_window faux → offer_segment n'envoie rien ; run_now envoie
#[test] fn window_across_midnight() // {days:[1..=7], start 22, end 6} : 23 h vrai, 3 h vrai, 12 h faux
#[tokio::test] async fn config_sent_only_when_changed() // deux passages même empreinte → 1 fichier config ; empreinte changée → 2 ; keep_configs 1 → 1
#[tokio::test] async fn manifest_rewrapped_on_new_passphrase() // nouvelle phrase → WrappedKey::unwrap(nouvelle) == même clé
```

- [ ] **Step 2:** `cargo test -p rustnvr-backup` → échec.
- [ ] **Step 3:** Implémenter.
- [ ] **Step 4:** `cargo test -p rustnvr-backup` → PASS ; clippy propre.
- [ ] **Step 5:** Commit `Backup engine: passes, schedule, retention and safety checks`.

---

### Task 7: Assemblage dans `rustnvr-app`, alertes, reprise de l'ancienne sauvegarde automatique

**Files:**
- Create: `crates/rustnvr-app/src/nvr/backup_jobs.rs`
- Modify: `crates/rustnvr-app/src/nvr.rs` (champ `backup_jobs: backup_jobs::BackupJobs` dans `Shared`, tâche lancée près de `autobackup::run`, abonnement `EventBus`), `crates/rustnvr-app/Cargo.toml` (`rustnvr-backup`)
- Modify: `crates/rustnvr-core/src/events.rs` (`NvrEvent::BackupState { job: String, name: String, problem: Option<String> }`), `crates/rustnvr-core/src/config.rs` (`WebhookEvent::Backup`), `crates/rustnvr-app/src/nvr/webhooks.rs` (comme `StorageState`, textes `notifications.backup*` dans les fichiers de mots du serveur), `crates/rustnvr-mqtt/src/lib.rs` (`<p>/backup_problem` `ON`/`OFF` dans l'état système, entité de découverte comme `storage_problem`), `crates/rustnvr-api/src/ws.rs` (laisser passer `BackupState`)

**Interfaces:**
- Consumes : `JobHandle`, `JobStatus`, `FolderTarget`, `ObjectTarget::s3`, `Ledger`, `Sources`, `BackupJobsConfig`, méthodes `Database::backup_*`.
- Produces (`backup_jobs.rs`, `pub(super)`) :
  - `BackupJobs::load(config_file: Option<&Path>) -> Self` (lit `backups.ui.toml`, `sealed::open_text`) ;
  - `async fn start(shared: Arc<Shared>, cancel: CancellationToken)` : crée un `JobHandle` par tâche activée, relance tout à chaque changement de réglages ;
  - `async fn view(shared: &Shared) -> rustnvr_api::BackupsView` ; `async fn set_settings(shared, input: BackupSettingsInput) -> Result<BackupsView, ControlError>` ; `async fn save_job(shared, id: Option<String>, input: BackupJobInput) -> Result<BackupsView, ControlError>` ; `async fn delete_job(shared, id) -> Result<BackupsView, ControlError>` (n'efface rien sur la destination, `backup_forget_job`) ; `run_job`, `confirm_deletes`, `async fn test_job(shared, id) -> Result<String /*describe*/, ControlError>` (écrit, liste puis supprime `<origin>/.rustnvr-probe`) ; `async fn recovery(shared, passphrase) -> Result<BackupRecovery, ControlError>` (phrase identique à celle enregistrée, sinon `Invalid`).
  - Première phrase enregistrée → `MasterKey::generate()` stockée ; phrase changée → la clé reste, manifestes réenveloppés au passage suivant.
  - Écriture du fichier : comme `autobackup::set` (scellé, 0600, atomique, en-tête de commentaire français).
- `Sources` de l'appli : source d'une caméra = première de `record.destinations` sans `remote` ; `problem` = `Destination::problem()` en `spawn_blocking` avec délai de 60 s ; `unbackable` = caméras sans telle destination ; `config_backup` = `backups::make` + SHA-256 (`ring::digest`) du JSON de `backup::collect` sans `created_ms` ; `image_roots` = `<data_dir>/thumbnails` et `<racine>/<timelapse::DIR>` des destinations locales ; `events_overlap` par `Database::events` filtrés.
- Événements : `SegmentFinished` → `offer_segment` de chaque tâche avec vidéos ; `SegmentsDeleted` → `retention_deleted`. `BackupState` publié aux transitions : plus de `alert_after_hours` sans succès, suppression bloquée, retour à la normale.
- Reprise : au chargement, si `backups.ui.toml` n'existe pas et que `backup.ui.toml` a `enabled = true`, créer la tâche `{ id: "config-auto", name: "Configuration (automatique)", legacy: true, target: Folder{destination}, contents: config seule, mode: Instant, config_every_days: Some(every_days), keep_configs: keep }`, recopier la phrase, écrire `backups.ui.toml`, puis réécrire `backup.ui.toml` avec `enabled = false` (rien d'autre ne change, fichiers existants gardés). `autobackup::run` ne tourne plus quand une tâche `legacy` existe ; les routes `/backup/auto` restent pour compatibilité.
- Capacité : `capabilities.backup_jobs = control présent && base ouverte` (`crates/rustnvr-api/src/routes.rs` près de `backup:`).

- [ ] **Step 1: Tests (module de tests de `backup_jobs.rs`)**

```rust
#[test] fn outbox_only_camera_is_reported() // caméra dont la seule destination a remote = Some → unbackable contient son id
#[test] fn legacy_settings_become_a_job() // dossier temporaire avec backup.ui.toml enabled → backups.ui.toml créé avec la tâche config-auto, backup.ui.toml enabled = false, phrase reprise
#[test] fn source_is_first_non_remote_destination() // destinations ["s3out","nas","local"] → "nas"
```

- [ ] **Step 2:** `cargo test -p rustnvr-app backup_jobs` → échec.
- [ ] **Step 3:** Implémenter.
- [ ] **Step 4:** `cargo test -p rustnvr-app backup_jobs && cargo test -p rustnvr-mqtt && cargo test -p rustnvr-core` → PASS.
- [ ] **Step 5:** Commit `Backup jobs wired into the NVR: events, alerts, migration of the automatic backup`.

---

### Task 8: API `/api/v1/backups`

**Files:**
- Modify: `crates/rustnvr-api/src/control.rs` (méthodes du trait `NvrControl` + DTO), `crates/rustnvr-api/src/backup.rs` (gestionnaires, `admin_only`), `crates/rustnvr-api/src/routes.rs` (routes), `crates/rustnvr-app/src/nvr.rs` (impl du trait vers `backup_jobs`), `API_CONTRACT.md`
- Test: `crates/rustnvr-app/tests/backup_jobs.rs`

**Routes (administrateurs, 403 sinon) :**

| Route | Corps | Réponse |
|---|---|---|
| `GET /backups` | — | `BackupsView` |
| `PUT /backups/settings` | `{ "origin", "passphrase"? }` | `BackupsView` |
| `POST /backups/jobs` · `PUT /backups/jobs/{id}` | `BackupJobInput` | `BackupsView` |
| `DELETE /backups/jobs/{id}` | — | `BackupsView` |
| `POST /backups/jobs/{id}/run` · `/confirm-deletes` | — | `BackupsView` |
| `POST /backups/jobs/{id}/test` | — | `{ "ok": true, "target": "S3 bucket/prefix" }` ou 400 `{ error }` |
| `POST /backups/recovery` | `{ "passphrase" }` | `{ "origin", "recovery_code", "targets": ["…"] }` |

```rust
pub struct BackupsView { pub origin: String, pub has_passphrase: bool, pub has_key: bool,
    pub jobs: Vec<BackupJobView>, pub rule_321: Rule321, pub destinations: Vec<String> /* ids utilisables en dossier */ }
pub struct BackupJobView { /* tous les champs de BackupJob sauf la clé S3 */ pub target: BackupTargetView, pub status: JobStatus /* re-sérialisé dans rustnvr-api, sans dépendre de rustnvr-backup */ }
pub enum BackupTargetView { Folder { destination: String }, S3 { endpoint, region, bucket, prefix, access_key_id, has_secret: bool } }
pub struct BackupJobInput { /* champs de BackupJob ; S3 : secret_access_key: Option<String>, absent → gardé */ }
pub struct Rule321 { pub copies: u32 /* 1 + tâches activées avec vidéos */, pub media: u32 /* supports distincts : disque local, chaque partage, prestataire */, pub offsite: bool, pub ok: bool }
```

- [ ] **Step 1: Test d'intégration (modèle : `tests/backup.rs`)**

```rust
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn backup_job_roundtrip() {
    // config avec une destination "nas" (require_mount = false, dossier temporaire)
    // PUT /backups/settings {origin:"maison", passphrase:"phrase-de-test"} → has_key true
    // POST /backups/jobs {id:"nas", target:{type:"folder",destination:"nas"}, contents:{config:true,…}} → 200
    // POST /backups/jobs/nas/run, attendre (≤ 10 s) que <nas>/.rustnvr-backups/maison/config/ contienne un .rnvrbak
    // POST /backups/recovery {passphrase:"mauvaise"} → 400 ; bonne → recovery_code de 14 groupes
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn job_view_has_no_secret() // tâche S3 enregistrée avec secret "SECRET-DE-TEST" : le texte de GET /backups ne le contient pas, has_secret true
```

- [ ] **Step 2:** `cargo test -p rustnvr-app --test backup_jobs` → échec.
- [ ] **Step 3:** Implémenter ; écrire la section `### /api/v1/backups` d'API_CONTRACT.md (français, même style que `/backup/auto`) et ajouter `backup_jobs` à l'exemple de `/capabilities`.
- [ ] **Step 4:** `cargo test -p rustnvr-app --test backup_jobs && cargo test -p rustnvr-api` → PASS.
- [ ] **Step 5:** Commit `API: backup jobs`.

---

### Task 9: Interface Paramètres → Sauvegarde

**Files:**
- Create: `web/src/components/settings/BackupJobs.tsx`, `web/src/components/settings/BackupJobEditor.tsx`, `web/src/components/settings/RecoverySheet.tsx`
- Modify: `web/src/types/api.ts`, `web/src/api/endpoints.ts`, `web/src/components/settings/BackupSettings.tsx` (la section `AutoBackup` remplacée par `<BackupJobs />` quand `capabilities.backup_jobs`, sinon gardée), `FILE_LABELS` + `'backups.ui.toml'`, `web/src/locales/en.json`, `web/src/locales/fr.json`, `FRONTEND.md`

**Ce que la page montre :**
- Carte **3-2-1** : trois pastilles (copies, supports, hors site), vertes/orange, phrase de conseil si une manque.
- Phrase secrète + origine ; bouton « Feuille de secours » (redemande la phrase) → `RecoverySheet` imprimable (`window.print()`, styles `@media print`), avec l'avertissement « sans cette feuille ni la phrase, la sauvegarde est perdue ».
- Liste des tâches : nom, destination (`describe`), contenu, mode, état (dernier succès, en attente, débit, espace), erreurs, bandeau « suppression massive bloquée » + bouton Confirmer ; boutons Lancer maintenant, Tester, Modifier, Supprimer (confirmation : « les fichiers déjà envoyés restent sur la destination »).
- Éditeur : nom ; type Dossier (liste `destinations`) ou S3 (endpoint, région, seau, préfixe, identifiant, clé secrète « laisser vide pour garder ») ; cases Configuration / Base / Vidéos (+ caméras, « seulement avec événements ») / Images ; Mode Instantané / Programmé (jours + heures) ; Conservation : Suivre le serveur / Garder N jours / Sans limite + taille max ; Compression Désactivée / Auto / Forte (texte d'aide sur la vidéo) ; Chiffrer (forcé pour S3) ; débit max ; options avancées repliées (nombre de configurations/bases gardées, fréquence de la base, alerte après N h).
- Démo (`useIsDemo`) : pas d'appel API, boutons désactivés avec `disabledReason`.
- Alerte visible ailleurs que dans la page (choix du plan) : `GET /system` gagne `backup_problem: bool` (une tâche en alerte), affiché dans le bandeau existant des problèmes de stockage.

- [ ] **Step 1:** Types et endpoints (`getBackups`, `setBackupSettings`, `createBackupJob`, `updateBackupJob`, `deleteBackupJob`, `runBackupJob`, `testBackupJob`, `confirmBackupDeletes`, `getRecoverySheet`), alignés sur Task 8.
- [ ] **Step 2:** Composants, clés i18n sous `backupJobs.*` dans `en.json` et `fr.json`.
- [ ] **Step 3:** `cd web && npm ci && npm run build` → succès (aucune clé inconnue, `fr.json` complet). **Ne jamais copier `web/dist` ailleurs.**
- [ ] **Step 4:** Commit `Interface: backup jobs in Settings → Backup`.

---

### Task 10: Documentation, version, vérification complète

**Files:**
- Modify: `CHANGELOG.md` (« Non publiée »), `ARCHITECTURE.md` (ligne `rustnvr-backup` du tableau des crates), `docs/FONCTIONNALITES.md`, `README.md` + `README.fr.md` (une ligne de fonctionnalité), `Cargo.toml` (version `2026.12.305`), `config.example.toml` si pertinent (non : réglages par l'interface)

- [ ] **Step 1:** Écrire les documents (français, sauf README.md).
- [ ] **Step 2:** `cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace` → tout vert.
- [ ] **Step 3:** `cd web && npm run build` → succès.
- [ ] **Step 4:** Essai réel : `cargo build --release`, lancer avec une caméra du testkit (ou `config.example.toml` adapté) dans un dossier temporaire, une tâche dossier instantanée chiffrée vers un second dossier, vérifier qu'un segment arrive et se déchiffre avec la clé de secours (petit binaire d'exemple `crates/rustnvr-backup/examples/decode.rs` : `decode <fichier> <clé de secours>`), puis arrêter.
- [ ] **Step 5:** Commit `Backup jobs: documentation, version 2026.12.305`, push `sauvegarde-etape1`, PR vers `perso` (dire ce qui a été testé et ce qui ne l'a pas été : S3 réel non testé sans compte).
