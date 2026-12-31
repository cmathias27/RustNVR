# Centre de contrôle — conception (2026-12-31)

Demande : réunir Vue d'ensemble, Mur d'écrans et Lecture dans un seul
onglet « Centre de contrôle » ; l'onglet Caméras affiche un aperçu de
chaque caméra ; l'IA sort des Paramètres dans son propre menu. Inspiration :
Synology Surveillance Station, UniFi Protect. Bureau d'abord, utilisable au
téléphone.

## Disposition

```
Centre de contrôle  [ Direct | Lecture ]        Par ligne [Auto 1 2 3 4]  [Mur plein écran]
┌──────────────── grille en direct ──────────────────┐ ┌─ Événements 24 h ─┐
│ ┌──────┐ ┌──────┐ ┌──────┐   chaque vignette :     │ │ …                 │
│ │ cam  │ │ cam  │ │ cam  │   son (sourdine), loupe │ ├─ Stockage ────────┤
│ └──────┘ └──────┘ └──────┘   (zoom), plein écran   │ └───────────────────┘
└────────────────────────────────────────────────────┘
 Frise 24 h de toutes les caméras (clic → Lecture à cet instant)

Vue en grand (/?camera=<id>) :
[← Toutes les caméras] Nom · état   [◀ ▶]  [Secondaire|HD] [Revoir] [Réglages] [⛶]
┌──────────── direct (zoom −/+/1:1, son, Parler) ─────┐ ┌─ PTZ ─────────────┐
│                                                     │ ├─ Haut-parleur ────┤
└─────────────────────────────────────────────────────┘ ├─ Événements 24 h ─┤
 Frise 24 h de cette caméra (clic → Lecture)            └───────────────────┘
```

## Décisions

1. **Une entrée de menu** « Centre de contrôle » (`/`), avec deux onglets en
   tête : « Direct » (`/`) et « Lecture » (`/playback`, page existante,
   gardée entière : multi-caméras, export, favoris, périodes protégées). Les
   adresses ne changent pas : favoris, liens Home Assistant et notifications
   restent bons. L'entrée est allumée sur `/` et `/playback`.
2. **Le mur** (`/mur`) reste la vue plein écran sans menus (tablettes, écrans
   muraux, kiosque) ; il sort du menu et s'ouvre par « Mur plein écran » du
   centre de contrôle. Ses réglages et `?solo=` ne changent pas.
3. **Grille** : mêmes vignettes qu'avant (ordre, caméras masquées, glisser),
   flux par défaut du serveur (secondaire quand il existe) : aucun décodage
   côté serveur. Téléphone : une caméra en grand, les autres en petit
   (comme avant).
4. **Son par caméra** : bouton haut-parleur sur chaque vignette d'une caméra
   qui enregistre le son. Coupé par défaut ; le son n'est demandé au serveur
   que quand on l'allume (pas de flux audio inutile). Plusieurs caméras
   peuvent être écoutées à la fois. Choix gardé par le navigateur
   (`rustnvr.control.sound`).
5. **Zoom** : zoom numérique (molette, pincement, glisser pour se déplacer,
   double-clic pour revenir, boutons − / + / 1:1). Toujours actif dans la vue
   en grand ; sur une vignette, la loupe l'active (la molette sert sinon à
   faire défiler la page, et le clic ouvre la vue en grand). Zoom optique :
   celui du PTZ. Jusqu'à ×8.
6. **Vue en grand** dans la même page (`/?camera=<id>`) : la grille est
   démontée, ses flux s'arrêtent. Échap ou « Toutes les caméras » revient à la
   grille ; ◀ ▶ (et flèches du clavier) passent à la caméra voisine. Flux
   secondaire ou HD au choix (si la caméra a un flux secondaire). Son et
   « Parler » sur l'image (comme la page de la caméra) ; à droite : PTZ (si
   capacité `ptz` et caméra motorisée), carte Haut-parleur (messages, dire),
   événements de la caméra sur 24 h (clic → Lecture à cet instant) ; dessous :
   frise de la caméra. « Revoir » ouvre Lecture sur cette caméra.
7. **Comptes lecteurs** : mêmes droits qu'avant (PTZ en lecture seule,
   « Parler » selon le droit de parler, pas de lien « Réglages » ni « Gérer »).
8. **Mode Bureau** : `/` et `/playback` sont une seule fenêtre (on passe de
   Direct à Lecture dans la fenêtre) ; le mur garde sa fenêtre.
9. **Onglet Caméras** : une colonne « Aperçu » (vignette 16:9) dans le tableau
   et en tête de chaque carte au téléphone ; clic → page de la caméra
   (réglages). Aperçu au moindre coût : direct du flux secondaire H.264
   (simple relais), sinon une image toutes les 15 s.
10. **Menu « IA »** (`/ai`, administrateurs) : reconnaissance d'objets et
    serveur MCP (`?tab=mcp`), retirés de Paramètres. `/settings?section=ai`
    renvoie vers `/ai`.
11. Barre du téléphone : Direct, Lecture, Événements, Plus.
12. Seule l'image est zoomée (`<video>` et masques), pas les boutons posés
    dessus (son, « Parler »). Calculs du zoom et de la caméra voisine dans
    `web/src/lib/control.ts`, testés par `npm test` (`node --test`, sans
    dépendance ajoutée).
13. Aucun changement côté serveur : tout repose sur les API existantes
    (`/live?audio=`, PTZ, talk, événements, snapshots).

## Ce qui a bougé

| Avant | Après |
|---|---|
| Menu « Vue d'ensemble » `/` | « Centre de contrôle » → Direct |
| Menu « Lecture » `/playback` | « Centre de contrôle » → Lecture (même adresse) |
| Menu « Mur d'écrans » `/mur` | bouton « Mur plein écran » du centre (même adresse) |
| Clic sur une vignette → Lecture en direct | vue en grand dans le centre |
| Paramètres → Intelligence artificielle | menu « IA » `/ai` |
