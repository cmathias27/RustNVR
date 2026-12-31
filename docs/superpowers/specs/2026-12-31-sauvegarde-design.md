# Sauvegarde intégrée (façon « Hyper Backup ») — conception

Date : 31/12/2026. Branche de départ : `perso` (fork `cmathias27/RustNVR`).
Règles du dépôt : [AGENTS.md](../../../AGENTS.md) (s'appliquent à tout ce qui suit).

## Intention

Protéger les enregistrements, les images et la configuration d'un RustNVR
contre **un disque qui lâche** et **la destruction physique du matériel**
(vol, incendie, casse). Une copie doit exister ailleurs, être tenue à jour
automatiquement (au fil de l'eau ou à heure fixe), et permettre de **tout
restaurer** (configuration, base, vidéos, images) sur une machine neuve,
**sans SSH** : tout se fait dans l'interface de RustNVR.

Destinations : un prestataire de stockage (S3 et compatibles, puis via
rclone Google Drive, OneDrive, Dropbox…), un partage/disque, ou **un autre
serveur RustNVR** qui peut aussi **montrer les vidéos reçues** comme le
serveur d'origine.

## Objectifs

1. Plusieurs **tâches de sauvegarde**, chacune : contenu, destination, mode
   (instantané ou programmé), conservation, compression, chiffrement, débit
   maximal.
2. Indicateur **3-2-1** : 3 copies (l'original + au moins 2 tâches), 2
   supports différents, 1 hors site.
3. Conservation au choix : **suivre la chronologie du serveur** (ce que la
   rétention supprime localement est supprimé sur la sauvegarde) ou
   **garder plus longtemps** (N jours, ou sans limite sur la sauvegarde).
4. Compression réglable (Désactivée / Auto / Forte) ; chiffrement avant
   l'envoi vers un prestataire.
5. Réception chez un autre RustNVR, **plusieurs origines**, que ce RustNVR
   ait ses propres caméras ou non ; les caméras reçues sont visibles en
   lecture seule (« Jardin — copie de Maison »).
6. Restauration complète ou partielle, y compris sur une installation neuve.
7. rclone en option, **configuré graphiquement dans RustNVR**, connexions
   OAuth (Google Drive…) comprises, sans SSH.

## Non-objectifs

- Aucun décodage ni réencodage vidéo (règle n°1 du projet), même pour
  « réduire » la sauvegarde.
- Pas de protection contre l'effacement par un attaquant ayant la main sur
  l'enregistreur (Object Lock, ajout seul) : écartée par l'utilisateur, la
  menace est physique.
- Pas de dédoublonnage par blocs : les segments sont immuables, la
  comparaison fichier par fichier (nom + taille) suffit.
- Pas de synchronisation dans les deux sens : origine → sauvegarde seulement.
- Pas de code Google Drive natif en Rust (rclone s'en charge).

## Anti-objectifs (échec même si « ça marche »)

- La sauvegarde ralentit, bloque ou fait échouer l'enregistrement.
- Un disque local mort, vide ou non monté **efface la sauvegarde** par effet
  miroir.
- Un mot de passe, jeton, clé ou adresse RTSP dans un journal, une ligne de
  commande visible dans `ps`, un test ou un commit.
- Une sauvegarde impossible à restaurer sans SSH, ou dont la clé est perdue
  sans que l'utilisateur ait été averti.
- Du CPU consommé pour rien (compression de vidéo par défaut, empreintes de
  fichiers entiers à chaque passage, balayages complets fréquents).

## Contraintes

- Monolithe modulaire : nouveau crate `rustnvr-backup`, qui ne dépend que de
  `rustnvr-core` (et de bibliothèques), assemblé dans `rustnvr-app`
  (`src/nvr.rs`) ; l'API dans `rustnvr-api` derrière le trait de contrôle
  existant (`NvrControl`).
- Lints du workspace (pas d'`unsafe`, pas d'`unwrap()` hors tests, doc sur
  tout élément public) ; clippy `-D warnings` propre.
- Travail bloquant (lecture de fichiers, chiffrement, balayages) hors du
  runtime Tokio : `spawn_blocking` ou thread dédié.
- Code, commentaires, journaux en anglais ; documents (API_CONTRACT,
  ARCHITECTURE, FRONTEND, `docs/`) en français ; README en deux langues ;
  CHANGELOG « Non publiée ».
- Interface : `web/src/types/api.ts` ↔ `dto.rs` ↔ API_CONTRACT.md ; aucun
  texte en dur (clés i18n dans `en.json` et `fr.json`) ; fonctions absentes
  signalées par `GET /capabilities` et affichées `Unavailable` ; tout bouton
  désactivé a un `disabledReason` ; pas de nouvelle bibliothèque de
  composants.
- Réglages écrits par l'interface dans un `*.ui.toml` (0600, écriture
  atomique), ajouté à la liste des fichiers de la sauvegarde de configuration
  (`backup.rs::FILES`).
- Les sauvegardes `.rnvrbak` existantes restent lisibles ; les réglages de la
  sauvegarde automatique actuelle (`backup.ui.toml`) ne sont pas perdus.

## Approches considérées

- **A. Module de sauvegarde intégré, rclone en option (choisie).** Moteur
  de miroir dans `rustnvr-backup`, destinations S3 (code repris de
  `rustnvr-remote`), dossier (disque/partage), récepteur RustNVR (API),
  puis rclone en option. Un seul format de restauration, aucune dépendance
  obligatoire, CPU maîtrisé. Le plus de code.
- **B. Tout par rclone.** Peu de code, mais sans rclone plus de sauvegarde,
  chiffrement au format rclone, réception chez un autre RustNVR par SFTP ou
  WebDAV ouvert sur son dossier, séparation des origines fragile. Écartée.
- **C. Étendre la file d'envoi de `rustnvr-remote` (copier au lieu de
  déplacer).** Le moins de code, mais mêle sauvegarde et enregistrement, sans
  planification, sans restauration complète ni réception. Écartée.

## Ce qui existe et qu'on réutilise

- `crates/rustnvr-app/src/backup.rs` : sauvegarde **chiffrée de la
  configuration** (Argon2id + ChaCha20-Poly1305, format `.rnvrbak`), aperçu
  et restauration fichier par fichier vérifiée avant écriture.
- `crates/rustnvr-app/src/nvr/autobackup.rs` : sauvegarde automatique de la
  configuration dans `.rustnvr-backups` d'une destination de stockage.
- `crates/rustnvr-remote` : clients S3 (`object_store`) et SFTP (`russh`).
- Arborescence des segments, source de vérité :
  `<racine>/<camera>/<AAAA-MM-JJ>/<AAAAMMJJTHHMMSS.mmmZ>.mp4` ; l'index
  SQLite (`segments` : destination, caméra, jour, fichier…) se reconstruit
  par balayage.
- Miniatures d'événements : `<data_dir>/thumbnails/<camera>/<id>.jpg`.
- `NvrEvent::SegmentFinished` sur l'`EventBus` (mode instantané).
- Rétention : `crates/rustnvr-recorder/src/retention.rs` (âge, taille,
  espace libre).

## Conception

### Contenu d'une tâche

Cases à cocher, par tâche :

| Contenu | Détail | Compression « Auto » |
|---|---|---|
| Configuration | le `.rnvrbak` existant (déjà chiffré par phrase) | oui (avant scellage) |
| Base de données | copie cohérente de SQLite (`VACUUM INTO` dans un fichier temporaire), événements, comptes (hachés), réglages | oui (zstd) |
| Vidéos | segments terminés `.mp4` (jamais `.part`), toutes caméras ou une liste ; option « seulement les segments qui contiennent un événement » ; option « sous-flux seulement » si un jour le sous-flux est enregistré | non (déjà compressé) |
| Images | miniatures d'événements, captures, time-lapses terminés | non |

Fréquence par contenu : vidéos/images selon le mode ; configuration à
chaque changement (mode instantané) ou à chaque passage ; base une fois par
jour (réglable).

### Destinations

| Type | Étape | Remarques |
|---|---|---|
| `folder` | 1 | une destination de stockage existante (`local` ou partage monté) ; même règle que l'actuelle : un partage non monté n'est jamais remplacé par le disque local |
| `s3` | 1 | Amazon, Backblaze, Wasabi, OVH, Scaleway, Google Cloud Storage (interop. S3), MinIO… ; mêmes champs que `S3Config` |
| `rustnvr` | 2 | un autre RustNVR (récepteur), par HTTPS, jeton d'origine |
| `rclone` | 4 | tout service rclone, configuré dans l'interface |

Abstraction dans `rustnvr-backup` : un trait de destination asynchrone
minimal : lister (nom, taille) sous un préfixe, envoyer un fichier en flux
(taille connue), supprimer, lire en flux, espace libre si connu. Chaque type
l'implémente ; le moteur ne connaît que le trait.

### Disposition sur la destination

```
<préfixe>/<origine>/
  rustnvr-backup.json              manifeste : format, origine, version, clé enveloppée
  config/rustnvr-config-AAAAMMJJ-HHMMSS.rnvrbak
  db/rustnvr-db-AAAAMMJJ-HHMMSS.sqlite.zst[.rnvr]
  videos/<camera>/<AAAA-MM-JJ>/<AAAAMMJJTHHMMSS.mmmZ>.mp4[.zst][.rnvr]
  images/thumbnails/<camera>/<id>.jpg[.rnvr]
  images/timelapses/…
  events/<camera>/<AAAA-MM-JJ>.jsonl.zst[.rnvr]   (étape 2 : événements pour la consultation)
```

`<origine>` : identifiant `[a-z0-9_-]` de l'installation (réglable, par
défaut tiré du nom d'hôte) ; permet plusieurs RustNVR dans un même seau.
Les noms restent lisibles (caméra, date) : c'est ce qui permet la
conservation et la comparaison sans rien déchiffrer. Le contenu, lui, est
chiffré.

### Chiffrement

- **Prestataire, dossier, rclone** : chiffré **par défaut** (désactivable
  pour `folder` seulement). Une **clé maîtresse** aléatoire de 256 bits par
  installation, enveloppée par la phrase secrète (Argon2id, comme
  `backup.rs`) et rangée dans le manifeste `rustnvr-backup.json` de chaque
  destination et dans le `*.ui.toml` des réglages. Restaurer ne demande
  donc que la phrase (ou la **clé de secours** imprimable, voir plus bas).
- Fichiers chiffrés **par morceaux** (ChaCha20-Poly1305, morceaux de
  64 Kio, nonce = préfixe aléatoire du fichier + compteur, dernier morceau
  marqué ; construction « STREAM ») : chiffrement en flux, mémoire bornée,
  lecture partielle possible à la restauration. En-tête magique propre
  (`RUSTNVR-BLOB1`). ChaCha20 : rapide sans AES matériel (ARM).
- **Récepteur RustNVR** : vidéos et images **en clair chez lui** (il doit
  pouvoir les lire), protégées pendant le transport par HTTPS. La
  configuration et la base restent **toujours chiffrées** avec la clé
  maîtresse : le récepteur les garde pour la restauration sans pouvoir les
  lire.
- **Feuille de secours** : à l'activation, l'interface montre et propose
  d'imprimer une page avec : origine, destinations, et la **clé de secours**
  (clé maîtresse en base32 groupé). Avertissement clair : sans phrase ni clé
  de secours, la sauvegarde est perdue. Rien de cela dans un journal.
- **Fonctionnement sans personne** (choix du concepteur) : le serveur garde
  la clé maîtresse **déballée** dans le fichier de réglages, scellée par
  `RUSTNVR_SECRET_KEY` quand elle est définie, sinon en clair en 0600 (même
  pratique que la phrase de `backup.ui.toml` aujourd'hui). **Une seule
  phrase** pour tout : la même enveloppe la clé maîtresse et scelle les
  `.rnvrbak`. Changer la phrase réenveloppe la clé dans le manifeste de
  chaque destination (la clé elle-même ne change pas, rien n'est
  rechiffré).

### Compression

Réglage par tâche : **Désactivée**, **Auto** (défaut : configuration, base,
journaux d'événements ; zstd niveau 3), **Forte** (tout, vidéos comprises,
zstd niveau 3 ; l'interface prévient que le gain sur la vidéo est de
quelques pour cent pour du CPU en plus). Compression avant chiffrement,
extension `.zst`.

### Modes

- **Instantané** : la tâche écoute `SegmentFinished` (et la création de
  miniatures) sur l'`EventBus` ; chaque fichier terminé entre dans une file
  **bornée** ; si la file est pleine (destination lente ou coupée), rien ne
  bloque : le fichier sera repris par le prochain rattrapage. Rattrapage
  (comparaison complète) au démarrage, après une coupure, et une fois par
  jour.
- **Programmé** : jours et plage horaire (« chaque nuit de 1 h à 6 h ») ; un
  passage compare et envoie ce qui manque, s'arrête à la fin de la plage et
  reprend au passage suivant.
- Dans les deux cas : **débit maximal** réglable (seau à jetons), **un ou
  deux envois en parallèle** par tâche au plus, lectures disque et
  chiffrement dans un fil dédié (basse priorité d'ordonnancement via
  `rustix`, sans `unsafe`), envoi réseau en tâche Tokio. L'enregistrement
  n'attend jamais la sauvegarde.

### Comparaison (CPU minimal)

- Un **état local** par tâche (table SQLite `backup_files` : tâche, chemin
  relatif, taille, date d'envoi) sait ce qui a été envoyé : un passage
  courant ne liste pas la destination.
- La destination n'est **listée** qu'au rattrapage quotidien ou sur demande
  (« Vérifier »), pour retrouver ce qui y manque ou y est en trop.
- Comparaison par chemin et taille, jamais par empreinte du fichier entier.

### Conservation et garde-fous

- **Source d'une tâche** (choix du concepteur) : pour chaque caméra, une
  seule destination d'enregistrement sert de source, la première de
  `record.destinations` qui n'est pas une file d'envoi S3/SFTP (sinon la
  caméra est signalée « non sauvegardable » : ses segments quittent le
  disque).
- **Suivre la chronologie** (choix du concepteur) : la rétention
  (`retention.rs`) publie la liste exacte des segments qu'elle supprime
  (nouvel événement sur l'`EventBus`, destination + chemin relatif) ; la
  tâche supprime **exactement ceux-là** sur la sauvegarde, s'ils viennent
  de sa source. Les suppressions non encore appliquées (destination
  coupée) sont gardées dans une table SQLite (`backup_pending_deletes`) et
  rejouées. Conséquences : les périodes protégées restent sur la
  sauvegarde tant qu'elles restent localement ; les segments déplacés par
  `rustnvr-remote`, effacés à la main ou disparus avec un disque mort
  **ne sont jamais** supprimés de la sauvegarde. **Jamais** de suppression
  sur la seule absence d'un fichier.
- **Garder plus longtemps** : N jours sur la sauvegarde (indépendant de la
  rétention locale), ou sans limite ; option de taille maximale.
- **Garde-fous** (non désactivables) :
  - aucune suppression si la destination d'enregistrement locale de la
    caméra n'est pas montrée saine (non montée, en lecture seule, erreur) ou
    ne contient **aucun** segment de cette caméra ;
  - un passage ne supprime jamais plus de 10 % des fichiers d'une caméra sur
    la sauvegarde ni des jours plus récents que ceux qu'il a vus localement :
    au-delà, la tâche s'arrête de supprimer et lève une **alerte**
    (« suppression massive bloquée ») jusqu'à confirmation dans l'interface ;
  - une caméra retirée de la configuration n'efface pas sa sauvegarde
    (conservée selon le réglage « garder plus longtemps », sinon jusqu'à
    suppression manuelle).
- Configurations et bases : les K dernières (réglable, défaut 14 bases, 30
  configurations).

### État, alertes, 3-2-1

- Par tâche : dernier succès, retard (fichiers et octets en attente, âge du
  plus ancien non envoyé), débit, dernière erreur (sans secret), espace
  utilisé/libre si connu.
- **Alerte** si aucun succès depuis X heures (défaut 24 h) ou si une
  suppression massive est bloquée : notification par les canaux existants
  (webhooks/ntfy/Telegram), entités MQTT / Home Assistant (état de chaque
  tâche, horodatage du dernier succès), bandeau dans l'interface.
- **Indicateur 3-2-1** dans la page : nombre de copies, supports distincts
  (disque local, partage, prestataire, autre RustNVR), au moins une hors
  site (prestataire, rclone ou RustNVR distant) ; conseil si une règle
  manque.
- **Vérification** périodique (défaut hebdomadaire) : quelques fichiers tirés
  au hasard sont relus, déchiffrés et leur structure MP4 contrôlée avec
  `rustnvr_recorder::scan` (pas de décodage) ; la configuration est ouverte
  à l'essai.

### Récepteur RustNVR (étape 2)

- Réglage « Recevoir des sauvegardes » (désactivé par défaut) avec un
  dossier de réception (par défaut `<data_dir>/received`, ou une destination
  de stockage).
- L'administrateur crée une **origine** (nom affiché, identifiant, quota
  optionnel, rétention plancher optionnelle : le récepteur **refuse** les
  suppressions de l'émetteur pour les fichiers de moins de N jours ; il
  peut aussi avoir sa propre durée maximale, appliquée par lui seul) et obtient un **code
  d'appairage** (adresse du récepteur + jeton secret à usage unique) qu'il
  colle dans la tâche de l'émetteur ; l'émetteur l'échange contre un jeton
  permanent limité à cette origine.
- Le jeton d'origine n'ouvre que les routes `/api/v1/vault/{origine}/…`
  (lister, envoyer, supprimer, lire), jamais le reste de l'API.
- Stockage : `<dossier>/<origine>/videos/<camera>/<jour>/<fichier>.mp4`
  (même disposition que les enregistrements, pour réutiliser le balayage et
  l'index) ; envoi dans `.part`, puis renommage atomique ; quota contrôlé.
- **Consultation** (case par origine, « Montrer les vidéos ») : les caméras
  de l'origine apparaissent comme caméras **en lecture seule**, sans flux
  (ni direct, ni détection, ni enregistrement), nommées « Jardin — copie de
  Maison », avec chronologie, lecture, export, miniatures et événements
  (reçus en JSONL par jour). **Décidé par l'utilisateur : consultation
  seulement.** Les caméras reçues sont dans la liste des caméras avec un
  badge « copie de <origine> », chronologie, lecture, export, miniatures,
  événements consultables et cherchables ; **pas** de direct, pas dans le
  mur ni le tableau de bord du direct, pas d'entités MQTT / Home Assistant,
  et leurs événements **ne déclenchent aucune notification** (webhooks,
  MQTT, WebSocket d'alerte). Les droits par caméra des comptes s'appliquent
  à elles. Identifiant interne sans collision avec les
  caméras locales (au constructeur de choisir le schéma, dans `[a-z0-9_-]`).
  L'accès suit les droits existants des comptes ; l'administrateur peut
  réserver une origine aux administrateurs.
- Plusieurs origines indépendantes (dossiers, quotas, jetons séparés) ; le
  récepteur peut avoir ses propres caméras.
- HTTPS exigé, sauf adresse privée (réseau local) avec avertissement.

### Restauration (étape 3)

- Page « Restaurer » : choisir une tâche existante **ou** « Ouvrir une
  sauvegarde » (type de destination + accès + phrase ou clé de secours),
  ce qui marche aussi sur une **installation neuve**. Choix du concepteur,
  pour la sécurité : pas de route sans authentification ; sur une
  installation neuve on crée d'abord l'administrateur (écran existant),
  puis la page propose « Restaurer depuis une sauvegarde ». Restaurer la
  base remplace les comptes par ceux de la sauvegarde (averti avant).
- **Base** (choix du concepteur) : **remplacement** du fichier SQLite au
  redémarrage, pas de fusion ; avant de remplacer, les sessions et l'état
  local de la sauvegarde (`backup_files`, `backup_pending_deletes`) sont
  vidés dans la base restaurée (l'état est reconstruit au premier
  rattrapage, qui liste la destination) ; les origines et jetons du
  récepteur de l'installation actuelle sont gardés.
- On voit : versions de configuration et de base, caméras et jours de
  vidéos disponibles, images.
- On choisit : configuration (aperçu et restauration existants), base
  (événements, comptes, réglages ; prise en compte au redémarrage), vidéos
  par caméra et plage de dates (vers la destination d'enregistrement de la
  caméra, `.part` → renommage, index reconstruit par balayage), images.
- Restauration en tâche de fond, reprenable (saute les fichiers déjà
  présents avec la même taille), basse priorité, avec progression.
- Depuis un récepteur RustNVR : même chose (l'émetteur reconstruit lit son
  origine chez le récepteur avec le jeton, ou un nouveau code d'appairage).

### rclone (étape 4)

- **Facultatif**, détecté au démarrage comme FFmpeg (`rclone version`) ;
  absent : type `rclone` `Unavailable` avec la raison. Ajouté à l'image
  Docker.
- RustNVR lance **un seul** `rclone rcd`, à la demande, sur
  `127.0.0.1:<port aléatoire>`, utilisateur et mot de passe aléatoires
  passés **par variables d'environnement** (`RCLONE_RC_USER`,
  `RCLONE_RC_PASS`), fichier de configuration `rclone.ui.conf` (0600, à
  côté de `config.toml`, compris dans la sauvegarde de configuration,
  `RCLONE_CONFIG`). Arrêté à l'arrêt de RustNVR. Sa sortie n'est jamais
  recopiée telle quelle dans le journal.
- **Configuration graphique** : la page liste les services
  (`config/providers`), puis suit la conversation non interactive de rclone
  (`config/create` avec `nonInteractive`, puis `config/update` avec
  `continue`, `state`, `result`) : chaque question de rclone (type, aide,
  exemples, obligatoire, avancée) est rendue en champ de formulaire générique
  (texte, mot de passe, liste, oui/non) ; les options avancées sont repliées.
  Ainsi tous les services marchent sans code propre à chacun.
- **OAuth sans SSH** (Google Drive, OneDrive, Dropbox…) : rclone sur le
  serveur ouvre son serveur de retour local et donne l'adresse
  d'autorisation ; l'interface l'ouvre dans un nouvel onglet. Après
  l'accord, le navigateur de l'utilisateur est renvoyé vers
  `http://127.0.0.1:53682/?…`, qui échoue sur son poste : l'interface lui
  demande de **coller l'adresse de cette page** ; RustNVR transmet la
  requête au serveur de retour de rclone sur la machine, qui récupère le
  jeton. Option : identifiant client OAuth personnel (champ prévu par
  rclone). **Risque à lever en premier dans l'étape 4** : vérifier ce
  mécanisme avec la version de rclone retenue ; repli possible : coller le
  jeton produit par `rclone authorize` sur un autre poste.
- Bouton « Tester » (`operations/about` ou liste de la racine) et espace
  libre affiché.
- Envois : RustNVR chiffre et compresse lui-même puis passe le flux à
  `operations/uploadfile` (pas de fichier temporaire), suppression par
  `operations/deletefile`, liste par `operations/list`. Débit par
  `core/bwlimit`.

## Découpage et livraison

Une branche et une PR par étape, **vers `perso`** sur `cmathias27/RustNVR`,
une à la fois ; chaque étape est une version testable (numéro de version au
format du dépôt, `rustnvr_core::release_version()`).

1. **Moteur + `folder` + `s3`** : crate `rustnvr-backup`, tâches, contenu,
   chiffrement, compression, modes, conservation et garde-fous, état,
   alertes, 3-2-1, page Paramètres → Sauvegarde. Reprise de la sauvegarde
   automatique actuelle comme une tâche « configuration vers dossier » (ses
   réglages et ses fichiers gardés ; choix du concepteur : cette tâche
   reprise continue d'écrire dans `<dest>/.rustnvr-backups/` avec les mêmes
   noms, rien n'est déplacé ; les nouvelles tâches utilisent la nouvelle
   disposition).
2. **Récepteur RustNVR** : origines, appairage, routes `vault`, stockage,
   consultation des caméras reçues.
3. **Restauration complète** et vérification périodique, reprise sur
   installation neuve.
4. **rclone** : détection, `rcd`, configuration graphique, OAuth sans SSH,
   destination `rclone`.

Avant chaque PR : `cargo fmt --all --check`, `cargo clippy --workspace
--all-targets -- -D warnings`, tests des crates touchés, `npm run build` si
`web/` change, CHANGELOG, API_CONTRACT, FRONTEND/ARCHITECTURE/docs mis à
jour ; la PR dit ce qui a été testé et ce qui ne l'a pas été.

## Tests

- Moteur : destination en mémoire (et `object_store` local), cas du disque
  vide/non monté (aucune suppression), suppression massive bloquée, reprise
  après coupure, file pleine en mode instantané.
- Chiffrement : aller-retour, morceau tronqué/modifié refusé, mauvaise
  phrase.
- S3 : contre un MinIO en conteneur si disponible, sinon sauté.
- Récepteur : deux instances dans le même test (émetteur → récepteur),
  jeton limité à son origine, lecture des caméras reçues.
- rclone : backend `local` de rclone ; tests sautés si rclone est absent.
- Aucun secret dans les fixtures ; journaux vérifiés sans secret.

## Laissé au constructeur

- Nom exact du fichier de réglages (`backups.ui.toml` ou extension de
  `backup.ui.toml`), schéma des routes (`/api/v1/backups/…`), forme des DTO.
- Schéma d'identifiant des caméras reçues.
- Découpage interne du crate, bibliothèque zstd (`zstd` ou `zstd-safe`),
  bibliothèque de chiffrement (`ring`, déjà utilisée).
- Mise en page de l'interface, dans le style existant des Paramètres.
