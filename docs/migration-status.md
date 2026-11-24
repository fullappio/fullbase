# État de la migration Rust/Cloudflare

Instantané de la branche `work/migration-rust-cloudflare`, HEAD `72430d61a0` au
rafraîchissement du 24 novembre 2026 (22:40 UTC), arbre en cours d'édition. La
référence Appwrite reste le commit
`f5ceb0b92ad128b13f81110b85f63d044d426654`.

## Registre

Le registre régénéré compte **1 510 contrats** :

| État | Nombre | Part |
|---|---:|---:|
| `implemented_unverified` | 99 | 6,6 % |
| `partially_implemented` | 720 | 47,7 % |
| `requires_review` | 570 | 37,7 % |
| `discovered` | 112 | 7,4 % |
| `requires_resolution` | 8 | 0,5 % |
| `blocked` | 1 | 0,1 % |

Les modules de service cartographiés pendant la vague en cours (avatars, webhooks, vidéos,
migrations, revues, notifications, usage, VCS, S3, alertes, mock) sont comptés partiels tant que
leur preuve de lot n'a pas été exécutée.

## Lots déjà commités

| Domaine | Preuve |
|---|---|
| Cache de listes | `database-list-cache.json` 15/15, preuve D1 |
| Relations : suppression, mise à jour, one-way, expansion, cascade, imbrication | 32/32, 17/17, 53/53, 32/32, 115/115, 28/28 |
| Chiffrement immédiat, différé et par lot | 7/7, 47/47 |
| Suppression de collection liée | 23/23, preuve D1 |
| Politique d'envoi Storage | 10 preuves Miniflare |
| Compression gzip Storage | 11 preuves Miniflare |
| Livraison Messaging et ordre global des destinataires | 8 preuves Miniflare, preuve de séquence |
| GraphQL | 22/22 |
| Attributs spatiaux et index fulltext/spatial/trigram | 28/28, preuve D1 |
| Realtime admin et impersonation | 3/3 candidate-only |
| Tâches planifiées D1/R2 | 11/11 Miniflare |
| Runtimes et spécifications | 15/15 Miniflare |

## Vague en cours

Les lots suivants sont implémentés ou en cours d'intégration dans l'arbre de travail :

- santé complète (`health.rs`) et sondes locales ;
- recherche plein texte et filtres géographiques des enregistrements ;
- compte, utilisateurs serveur, équipes, téléphone et LDAP ;
- avatars, webhooks signés, chiffrement des objets Storage ;
- vidéos, migrations, revues/advisor, notifications, usage, VCS, S3, alertes/moniteurs, mock ;
- console admin, fonctions/sites à l'exécution, sites statiques, runtimes ;
- présence et MQTT, tâches planifiées et nettoyages ;
- GraphQL, accès/clés/scopes, cœur HTTP ;
- crates de base : auth, validateurs, image, locale, emails, domaines, DSN, user-agent.

Chaque lot doit fournir sa preuve locale avant d'être compté comme vérifié.

## Reproduction locale

```sh
cargo +1.99.1 build --locked --offline -p fullboard-migration
cargo +1.99.1 test -p utopia-auth -p utopia-validators -p utopia-image -p utopia-locale --offline
cd crates/fullboard/worker
RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true worker-build --profile worker --out-dir build -- --locked
```

Les preuves D1 utilisent le module Python `sqlite3` sur
`v3/d1/miniflare-D1DatabaseObject/*.sqlite`. Les preuves Storage, Messaging, Webhooks, Avatars,
Vidéos et Realtime utilisent Miniflare v5 avec `modules` et `modulesRoot`. Ne lancer qu'un seul
`worker-build` à la fois.

## Commandes opérationnelles

`fullboard-migration` expose `queue-count-*`, `queue-retry`, `maintenance`, `stats-resources`,
`usage-setup`, `vars` et `doctor` contre un état local Wrangler/D1. Voir
[`ops.rs`](../crates/fullboard/migration/src/ops.rs) et le RFC.

## Audits de couverture

- Console : 967 / 1 011 appels servis (95,6 %), 44 manquants, 554 surfaces Cloud-only. Détail dans
  [`console-api-coverage.md`](console-api-coverage.md).
- SDK : 758 / 789 méthodes verrouillées servies (96,1 %), 26 manquantes, 16 partielles, 21 routes.
  Détail dans [`sdk-api-coverage.md`](sdk-api-coverage.md).
- Configuration : chaque catalogue `app/config` consommé est couvert par une preuve, avec trois
  écarts suivis (`rows.read`, `documents.read`, extension `.war`). Détail dans
  [`config-coverage.md`](config-coverage.md).
- E2E : 18 services partiels, 4 couverts par preuve seule, 13 sans scénario dédié. Détail dans
  [`e2e-coverage.md`](e2e-coverage.md).
- Les priorités restantes sont listées dans les deux rapports et dans le RFC.

## Blocages externes

- **Parité A/B** : PHP, Composer, les bases et Docker ne sont pas installés sur cette machine. Les
  scénarios croisés ne peuvent pas être exécutés ; les preuves candidate-only, D1 et Miniflare sont
  la limite vérifiable ici.
- **Déploiement Cloudflare** : les identifiants et les ressources distantes sont absents. La
  publication et la campagne sur le réseau réel ne peuvent pas être exécutées.
- **Console** : `apps/console` est le projet Bun/TanStack de référence. Bun n'est pas installé et
  les dépendances réseau manquent ; le bundle frontend n'est pas reconstruit ici. Le Worker sert
  les redirections et les API console.

## Sécurité

L’audit statique [`security-review.md`](security-review.md) a confirmé une faille critique
d’autorisation VCS en mode admin (tout compte console pouvait atteindre les installations d’un
autre projet), une clé de chiffrement Storage qui acceptait le placeholder livré, et une
vérification SigV4 S3 qui rejetait toute signature valide. Les correctifs sont en cours dans les
modules concernés ; tant qu’ils ne sont pas prouvés, la migration n’est pas déclarée terminée.

## Limites connues

- `zstd` reste en 501 faute de codec natif ; l'antivirus est désactivé et le prouve.
- Le courriel est envoyé par la liaison `AUTH_EMAIL` sans file centrale ; le planificateur ne fait
  qu'un recensement des envois en attente.
- Les captures d'écran et le renouvellement de certificats dépendent d'un service edge absent ;
  l'expiration est signalée, l'émission n'est pas inventée.
- Les certificats, domaines, files Cloudflare, la console frontend et la parité A/B exigent des
  ressources ou des identifiants absents de cette machine.
- Le déploiement `wrangler.toml` reste une configuration locale (noms `-local`, identifiant D1
  factice, aucune route d'entrée) ; voir [`deployment.md`](deployment.md).