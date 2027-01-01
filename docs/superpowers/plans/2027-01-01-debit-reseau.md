# Débit réseau et processeur sur toute la machine — plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** mesurer réception/envoi de la carte de la route par défaut, l'afficher en direct (barre du haut bureau + interface standard, bulle avec courbe au survol) et dans Statistiques (un graphique, deux courbes masquables) ; afficher le processeur de RustNVR sur toute la machine.

**Architecture:** lecture `/proc/net/route` + `/proc/net/dev` dans `sysinfo.rs`, débit calculé par le relevé de 2 s (`state.rs::run_sampler`), poussé dans `SystemDto.network` et agrégé par minute dans `usage_minutes` (migration 0020). Interface : composant `NetworkIndicator` partagé par `Desktop.tsx` et `Topbar.tsx`, graphique double dans `UsageStats.tsx`.

**Tech Stack:** Rust (axum, sqlx SQLite), React + TypeScript, SVG fait main (pas de bibliothèque de graphiques).

**Spec:** `docs/superpowers/specs/2027-01-01-debit-reseau-design.md`

## Global Constraints

- Pas de `unwrap()` hors tests, doc sur chaque élément public, clippy `-D warnings`.
- Aucun mot dans le code : clés i18n dans `en.json` **et** `fr.json`.
- Pas de bibliothèque de graphiques ; palette fixe de `index.css` (`info` = réception, `accent` = envoi).
- `types/api.ts` suit `dto.rs` ; API_CONTRACT.md (français) mis à jour ; ligne CHANGELOG sous « Non publiée ».
- Compilation via `~/bin/cargo-doux`, une seule à la fois ; tests complets sur la CI.

## Review Focus

- Pas de route par défaut (conteneur `--network none`, machine hors ligne) → `network: null`, « — » affiché, aucun plantage.
- Compteur qui recule (carte changée, redémarrage de l'interface) → pas de débit négatif ni énorme : mesure sautée.
- Plusieurs routes par défaut → la plus petite métrique.
- Serveur ancien sans `network` ni `net_rx` → l'interface affiche « — » / masque la mesure.
- Pas de base de données (`capabilities.usage` faux) → la bulle montre le débit actuel sans courbe, avec une phrase d'explication.

---

### Task 1: lecture de la carte et débit (Rust)

**Files:** Modify `crates/rustnvr-api/src/sysinfo.rs`, `crates/rustnvr-api/src/state.rs`, `crates/rustnvr-api/src/dto.rs`.

**Interfaces — Produces:**
- `pub fn default_route_interface(route: &str) -> Option<String>` (texte de `/proc/net/route`).
- `pub fn interface_bytes(dev: &str, name: &str) -> Option<(u64, u64)>` (rx, tx, texte de `/proc/net/dev`).
- `pub struct NetSample { pub interface: String, pub rx_bytes: u64, pub tx_bytes: u64, pub at: Instant }` + `NetSample::read() -> Option<NetSample>` + `fn kbps_since(&self, before: &NetSample) -> Option<(f64, f64)>` (None si interface différente, compteur qui recule ou durée nulle).
- `Live.network: Option<NetworkDto>` ; `dto::NetworkDto { interface: String, rx_kbps: f64, tx_kbps: f64 }` ; `SystemDto.network: Option<NetworkDto>`.

- [ ] Tests (`sysinfo.rs`) : `default_route_picks_lowest_metric` (deux lignes `00000000`, métriques 600 et 100 → celle à 100), `no_default_route_gives_none`, `interface_bytes_reads_rx_and_tx` (ligne `  eth0: 1000 … 2000 …` → (1000, 2000), colonnes 1 et 9), `kbps_since_skips_a_counter_going_back`, `kbps_since_computes_both_ways` (1 s, +125 000 o → 1000 kbit/s).
- [ ] Implémenter, brancher dans `run_sampler` (lecture dans la boucle, `live.network`), remplir `SystemDto.network` là où `cores` est rempli.
- [ ] `cargo-doux test -p rustnvr-api sysinfo` → PASS ; commit.

### Task 2: historique par minute

**Files:** Create `crates/rustnvr-storage/migrations/0020_usage_network.sql` (LF) ; Modify `crates/rustnvr-storage/src/lib.rs`, `crates/rustnvr-api/src/usage.rs`, `state.rs`, `API_CONTRACT.md`.

**Interfaces:** `UsageMinute.net_rx`, `UsageMinute.net_tx: Option<MeanPeak>` (kbit/s, serveur seulement) ; `measures()` passe à 8 ; `Sample.net_rx/net_tx: Option<f64>` ; `UsagePoint.net_rx/net_tx: Option<[f64; 2]>`.

- [ ] Migration : `ALTER TABLE usage_minutes ADD COLUMN net_rx_mean REAL;` (+ `net_rx_peak`, `net_tx_mean`, `net_tx_peak`).
- [ ] Étendre `usage_minutes_round_trip` (storage) et `a_minute_gives_mean_and_peak` (usage.rs) avec `net_rx`/`net_tx` ; `minutes_are_grouped_into_steps` vérifie `net_rx` groupé.
- [ ] Implémenter ; API_CONTRACT : `net_rx`, `net_tx` dans les points, `network` dans `/system`.
- [ ] `cargo-doux test -p rustnvr-storage usage` et `-p rustnvr-api usage` → PASS ; fmt + clippy ; commit.

### Task 3: interface — types, processeur sur toute la machine, Statistiques

**Files:** Modify `web/src/types/api.ts`, `web/src/components/settings/UsageStats.tsx`, `web/src/pages/SettingsPage.tsx`, `web/src/data/demo/demoSource.ts`, locales.

- [ ] Types : `NetworkInfo { interface: string; rx_kbps: number; tx_kbps: number }`, `SystemInfo.network?: NetworkInfo | null`, `UsagePoint.net_rx?/net_tx?: MeanPeak`.
- [ ] Processeur : dans `UsageStats`, `cpu` (tuile, graphique, colonne par caméra, ligne « RustNVR (commun) ») divisé par `view.cores` ; plafond du graphique 100 ; texte `processorInOfOneCore` remplacé. Fiche Système (`SettingsPage`) : `service_cpu_percent` et `process_cpu_percent` divisés par `system.cores` quand connu, aides mises à jour.
- [ ] Mesure `net` : une tuile « Réseau (carte) » (moyenne ↓ / ↑), graphique `DualChart` : deux courbes (moyenne en trait, pic en aire légère), deux boutons bascule « Reçu » / « Envoyé » (au moins un reste actif), survol donne les deux valeurs.
- [ ] Démo : `network` inventé (`eth0`, ~8 000 / ~600 kbit/s variables).
- [ ] `cd web && npm run typecheck` → OK ; commit.

### Task 4: indicateur de la barre du haut (bureau + standard)

**Files:** Create `web/src/components/layout/NetworkIndicator.tsx` ; Modify `Desktop.tsx` (remplace `Figure Réseau` et `useReceivedKbps`), `Topbar.tsx` (nouvel élément après RAM/GPU), `data/source.ts`/`liveSource.ts`/`demoSource.ts` (retirer `receivedKbps` s'il n'a plus d'usage), locales.

- [ ] `NetworkIndicator({ variant: 'desktop' | 'topbar' })` : lit `useLive(s => s.system?.network)` ; affiche `↓ {formatBitrate(rx)} ↑ {formatBitrate(tx)}` ou « — ». Survol (pointerenter, fermeture 200 ms après pointerleave de l'ensemble déclencheur + bulle ; focus clavier aussi) ouvre une bulle : nom de l'interface, choix 1 h / 24 h / 7 j (`Segmented`, mémorisé en `localStorage` clé `rustnvr.netPeriod`, lecture/écriture dans try/catch), `DualChart` réutilisé (exporté depuis un fichier partagé `components/charts/DualChart.tsx`) sur la série serveur de `getUsage(period)`, rechargé chaque minute tant qu'ouverte. Sans `capabilities.usage` ou en démo : phrase « historique indisponible ».
- [ ] `npm run build` (vers `--outDir /tmp/rustnvr-dist` pour ne pas toucher `web/dist` ? — `web/dist` est servi : build normal accepté ici, c'est le dépôt) → OK, i18n complet ; commit.

### Task 5: fin

- [ ] CHANGELOG « Non publiée » ; `cargo fmt --all --check`, clippy ; relecture opus de la branche ; PR vers `perso`, CI verte, fusion, release (règles de publication autonome).
