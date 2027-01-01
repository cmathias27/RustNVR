# Débit réseau (envoi / réception) et processeur sur toute la machine

## Pourquoi

Voir si la connexion sature pendant les sauvegardes en ligne, et analyser le
fonctionnement après coup. L'indicateur « Réseau » actuel n'additionne que
le débit reçu des caméras (flux principaux) : il ne voit ni ce qui part
(sauvegardes, navigateurs, rediffusion) ni le reste du trafic.

Deuxième point : le processeur de RustNVR est affiché « sur un cœur »
(jusqu'à 400 % sur 4 cœurs) dans Paramètres → Statistiques et dans la fiche
Système, alors que la barre du haut le ramène déjà à toute la machine.

## Objectifs

- Mesurer la réception et l'envoi de **la carte réseau de la route par
  défaut** (`/proc/net/route`, puis ses compteurs dans `/proc/net/dev`).
  Sur le Pi : la vraie carte. Dans Docker : l'`eth0` du conteneur.
- Barre du haut (bureau et interface classique) : « ↓ 12 Mbit/s ↑ 3 Mbit/s ».
  Au survol, une bulle avec la courbe des deux sens ; durée 1 h (défaut),
  24 h ou 7 j, retenue par le navigateur. La bulle reste ouverte tant que la
  souris est dessus.
- Paramètres → Statistiques : une mesure « Réseau (carte) » dont le
  graphique montre **réception et envoi ensemble**, chacun affichable ou
  masquable. Moyenne et pic par minute, gardés 7 jours comme le reste.
- Processeur de RustNVR affiché en part de toute la machine (100 % = tous
  les cœurs) partout : tuiles et graphique des statistiques, colonne par
  caméra, fiche Système.

## Non-objectifs

- Pas de choix de carte dans la configuration (ajoutable plus tard).
- Pas de somme de toutes les cartes (Docker et VPN compteraient deux fois).
- Pas de débit par programme ou par connexion.

## Approches envisagées

1. **Carte de la route par défaut** — retenue (choix de l'utilisateur) :
   c'est elle qui sature, même code sur le Pi et dans Docker. Le trafic
   purement local vers une autre carte n'est pas compté.
2. Toutes les cartes sauf `lo` — écartée : double comptage (docker0, veth,
   VPN).
3. Carte choisie dans la configuration — écartée pour l'instant : un
   réglage de plus pour un cas rare.

## Conception

- **Lecture** (`rustnvr-api/src/sysinfo.rs`) : `NetSample::read()` trouve
  l'interface de la route par défaut (destination `00000000`, la plus petite
  métrique) et lit ses octets reçus / envoyés. Le relevé de `state.rs`
  (toutes les 2 s) en tire deux débits en kbit/s ; un compteur qui recule
  (carte changée, remise à zéro) donne « pas de mesure » pour ce tour.
- **Direct** : `SystemDto.network` = `{ interface, rx_kbps, tx_kbps }` ou
  `null`, poussé par le WebSocket `system` comme le reste.
- **Historique** : migration `0020` ajoute `net_rx_mean/peak` et
  `net_tx_mean/peak` à `usage_minutes` (portée serveur seulement) ;
  `UsagePoint` gagne `net_rx` et `net_tx`. Les anciennes minutes restent
  sans ces valeurs.
- **Bulle** : lit `GET /usage?period=…` (série du serveur) à l'ouverture
  puis chaque minute tant qu'elle est ouverte. Sans base (`capabilities.usage`
  faux) : la bulle ne montre que le débit actuel et dit pourquoi.
- **Processeur** : les valeurs stockées restent « sur un cœur » ; seul
  l'affichage divise par `cores` (de `/usage` ou de `/system`). Textes
  d'aide mis à jour.
- Démo : valeurs de réseau inventées dans le flux `system` ; pas
  d'historique (comme les statistiques).

## Laissé au constructeur

Couleurs des deux courbes (palette fixe de `index.css` : `info` pour la
réception, `accent` pour l'envoi), forme exacte de la bulle, textes.
