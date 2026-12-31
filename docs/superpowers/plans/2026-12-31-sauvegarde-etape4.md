# Sauvegarde intégrée, étape 4 : rclone, configuré dans l'interface — plan

> Pour l'exécutant : TDD, commits fréquents, compilation **une seule à la fois** avec `~/bin/cargo-doux`. Lire `AGENTS.md`.

**Spec :** [../specs/2026-12-31-sauvegarde-design.md](../specs/2026-12-31-sauvegarde-design.md) §« rclone ». Exigence de l'utilisateur : **tout se configure dans l'interface de RustNVR, OAuth (Google Drive…) compris, sans SSH**.

## Décisions

1. **Facultatif** : rclone détecté au démarrage comme FFmpeg (`rclone version`, chemin `rclone` ou `RUSTNVR_RCLONE`). Absent : `capabilities.rclone = false`, le type « rclone » de l'éditeur est désactivé avec sa raison (`disabledReason`). Docker : `rclone` ajouté au `apt-get install` de l'image (paquet Debian ; `config/create` non interactif existe depuis rclone 1.56).
2. **Un seul `rclone rcd`**, lancé à la première utilisation, `--rc-addr 127.0.0.1:<port libre>`, `--rc-serve`, utilisateur et mot de passe aléatoires passés par `RCLONE_RC_USER` / `RCLONE_RC_PASS` (jamais en argument), `RCLONE_CONFIG=<dossier de config.toml>/rclone.ui.conf` (0600, ajouté à `backup.rs::FILES` ; sa clé `password` éventuelle est déjà chiffrée par rclone lui-même), `nice` +10. Relancé s'il meurt (au plus 1 fois par minute), arrêté avec RustNVR. Sa sortie n'est **jamais** recopiée telle quelle dans le journal (seulement « rclone exited with status N »).
3. **Client rc** (`crates/rustnvr-backup/src/rclone.rs`, reqwest) : `config/providers`, `config/listremotes`, `config/get`, `config/create` / `config/update` (`opt: { nonInteractive: true, obscure: true }` puis `continue`, `state`, `result`), `config/delete`, `operations/list` (`recurse: true`, `noModTime`), `operations/uploadfile` (multipart en flux depuis le `Body`), `operations/deletefile`, `operations/about`, `core/bwlimit`; lecture d'un fichier par `GET /[remote:chemin]/fichier` (`--rc-serve`). Délais : 30 s par appel de config, rien par envoi (le flux avance).
4. **`RcloneTarget`** implémente `Target` (`remote: "drive:"`, `path`) ; `offsite() = true` sauf type `local`/`alias` ; chiffrement **toujours** (comme S3). `BackupTargetConfig::Rclone { remote, path }`.
5. **Configuration graphique** : l'API relaie la conversation de rclone : `POST /rclone/remotes` `{ name, type }` → première question ; `POST /rclone/remotes/{name}/answer` `{ state, result }` → question suivante ou fin. Chaque question (`Option`: `Name`, `Help`, `Type`, `Default`, `Examples`, `Required`, `IsPassword`, `Exclusive`, `Advanced`) est rendue par un formulaire **générique** (texte, mot de passe, liste, oui/non ; avancées repliées) : tous les services marchent sans code propre à chacun. `GET /rclone` (disponible ? remotes avec leur type, jamais leurs secrets), `DELETE /rclone/remotes/{name}`, `POST /rclone/remotes/{name}/test` (`operations/about` ou liste de la racine). Noms `[A-Za-z0-9_-]`.
6. **OAuth sans SSH** (Google Drive, OneDrive, Dropbox, Box, pCloud…) : quand rclone demande `config_is_local`, RustNVR répond **false** ; rclone demande alors un jeton (`config_token`). Pour l'obtenir, RustNVR lance sur le serveur `rclone authorize <type> [client_id client_secret] --auth-no-open-browser` (variables d'environnement, pas d'argument secret), lit dans sa sortie l'adresse `http://127.0.0.1:53682/auth?state=…`, la demande **lui-même** sans suivre la redirection et donne à l'interface l'adresse du fournisseur (`Location`). L'utilisateur l'ouvre dans un nouvel onglet, accepte ; son navigateur est renvoyé vers `http://127.0.0.1:53682/?state=…&code=…`, qui échoue chez lui : l'interface lui demande de **coller l'adresse de cette page** ; RustNVR la rejoue sur `127.0.0.1:53682` (même `state`, vérifié), `rclone authorize` imprime le jeton JSON, RustNVR le donne comme réponse à rclone. Délai 10 min, un seul à la fois ; le processus est tué s'il est abandonné. Repli affiché : coller le jeton obtenu avec `rclone authorize "<type>"` sur un autre ordinateur.
7. **Aucun secret** des remotes renvoyé par l'API (`config/get` filtré : `token`, `pass`, `password`, `secret`, `client_secret`, `key`, `service_account_credentials`… remplacés par `•••`).

## Tests

- Client rc et `RcloneTarget` contre un vrai `rclone rcd` avec un remote `local` dans un dossier temporaire (put, list, get, delete, about) ; **sautés** si rclone est absent (message au lieu d'échec), comme FFmpeg.
- Conversation de configuration d'un remote `local` puis `alias` par l'API (`tests/rclone.rs`), et d'un type à questions (ex. `sftp` : questions hôte, utilisateur, mot de passe) jusqu'à la fin.
- Extraction de l'adresse d'autorisation et rejeu du retour : test unitaire avec un faux serveur sur un port libre qui imite `rclone authorize` (pas de vrai Google).
- Aucune valeur secrète dans `GET /rclone`, ni dans le journal (le test lit le `LogBuffer`).

## Interface

Paramètres → Sauvegardes, section « Services en ligne (rclone) » : liste des services configurés, « Ajouter » (choix du type parmi `config/providers`, puis les questions), « Tester », « Supprimer » ; pour l'OAuth, les deux étapes ci-dessus avec des explications pas à pas. Dans l'éditeur de tâche, type « Service en ligne (rclone) » : service + dossier.

Docs (API_CONTRACT, FRONTEND, FONCTIONNALITES, DOCKER si l'image change, CHANGELOG `## 2026.12.308 (fork, 2026-12-31)`, README en/fr), version 2026.12.308. Le test de bout en bout avec un vrai compte Google n'est **pas** possible ici : le dire dans la PR.
