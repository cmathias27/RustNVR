# Activité de la sauvegarde (façon Cloud Sync)

## Pourquoi
L'utilisateur veut voir, comme dans Cloud Sync, que la sauvegarde avance vraiment,
à quelle vitesse, et quel fichier part. Les 3 derniers messages sont aussi repris
dans la cloche (barre du haut et barre des tâches du bureau).

## Objectifs / non-objectifs
- Oui : fichier en cours (nom lisible, pas le nom chiffré), progression, vitesse
  instantanée ; liste des derniers fichiers envoyés / en échec ; messages de rclone.
- Non : historique persistant (vidé au redémarrage), notifications poussées à toutes
  les pages, statistiques rclone `core/stats`.
- Anti-objectif : coût CPU ou réseau quand personne ne regarde (AGENTS.md).

## Approches
- **A (choisie)** : journal en mémoire tenu par RustNVR, lu à la demande.
- B : diffusion WebSocket continue (trafic même sans lecteur) — écartée.
- C : `core/stats` de rclone (noms chiffrés, pas de local/S3) — écartée.

## Conception
**Moteur (`rustnvr-backup`)** — nouveau `activity.rs` :
- par tâche, anneau de 200 entrées `{seq, at_ms, kind, label, bytes, ms, message}`,
  `kind` ∈ `sent | failed | pass_start | pass_end | rclone` ;
- transfert en cours `{label, kind, done_bytes, total_bytes, rate_bps}` ; vitesse
  lissée sur ~5 s ; octets comptés en enveloppant le `Body` dans `send_file`
  (marche pour toutes les destinations) ;
- `label` = libellé lisible (caméra + heure, « configuration », « base », image…),
  construit là où le fichier est choisi.

**rclone** : stderr aujourd'hui jeté → `--log-level NOTICE`, lecture ligne à ligne,
messages ajoutés (tronqués à 300 caractères) aux tâches qui utilisent rclone.
Aucun secret n'y passe (ni jeton ni mot de passe rc), filtrage prudent quand même.

**API** : `GET /api/v1/backups/activity?since=<seq>` (administrateurs) → par tâche :
transfert en cours + entrées après `since`. Documenté dans API_CONTRACT.md.

**Interface** :
- onglet « Activité » dans Sauvegarde ; lecture toutes les 1,5 s seulement si
  l'onglet est affiché et la page visible ;
- cloche : rubrique « Sauvegarde » avec les 3 dernières entrées, lue à l'ouverture
  (administrateurs, capacité `backup_jobs`) ;
- textes via i18n dans toutes les langues ; les messages rclone restent bruts.

**Livraison** : docs FONCTIONNALITES.md + CHANGELOG, version 2027.1.106, PR vers
`perso`, CI verte puis publication (règle autonome).

## Laissé au constructeur
Format exact des libellés, mise en forme des lignes, seuil de troncature.
