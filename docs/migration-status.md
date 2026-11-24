# État de la migration Rust/Cloudflare

Instantané de la branche `work/migration-rust-cloudflare`, HEAD `2db9504eee` au
rafraîchissement du 24 novembre 2026 (23:02 UTC), arbre en cours d'édition. La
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

## Schéma D1

`crates/fullboard/worker/migrations` compte **122 fichiers au comptage de 23:02 UTC**, de
`0001_platform.sql` à `0136_storage_upload_envelope.sql`. Les numéros `0102`, `0113`,
`0115`–`0117` et `0120`–`0129` ne sont pas utilisés. La collision `0132` observée
pendant le rafraîchissement a été résolue : le fichier d'enveloppe Storage est devenu
`0136_storage_upload_envelope.sql` et `0132` ne nomme plus que
`0132_cleanup_indexes.sql`. L'arbre ajoutait encore des migrations pendant ce
rafraîchissement : recompter avant de s'appuyer sur le chiffre.

La base locale est encore à `0099_list_cache.sql` : **99 appliquées, 23 en attente**
(`0100`, `0101`, `0103`–`0112`, `0114`, `0118`, `0119`, `0130`–`0136`). Les
dernières migrations couvrent les services (identité/adresses, notifications/usage,
plateforme projet, VCS, console admin, alertes), le registre et le bail des tâches
planifiées (`0119_worker_jobs.sql`, `0134_worker_cron.sql`), les schedules
(`0135_worker_schedules.sql`), l'identifiant monotone de l'outbox
(`0130_outbox_autoincrement.sql`), les contraintes d'intégrité des relations
(`0131_relation_integrity.sql`), les index de rétention
(`0132_cleanup_indexes.sql`), l'enveloppe de l'envoi Storage
(`0136_storage_upload_envelope.sql`) et l'instantané de la ligne précédente pour les
lots d'écriture (`0133_record_batch_previous.sql`).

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
| Sécurité des modules portés | 14 constats corrigés, 3 partiels, 3 ouverts (`security-verification.md`) |

Depuis cet instantané, l'arbre a aussi reçu le durcissement du cœur HTTP et de l'analyse des
plages d'envoi, les routes revues/repositories/rapports, les scénarios realtime edge et leur CI,
les sondes de santé D1/R2/Durable Object, la configuration Workers Logs/traces et file de rebut,
ainsi que le runner de campagne locale. Ces lots sont présents dans le code ; seuls ceux du
tableau ci-dessus ont une preuve de lot enregistrée.

## Vérification

- La vérification de types du Worker (`cargo +1.99.1 check --offline -p fullboard-worker`)
  passe sur l'instantané de référence.
- La construction finale (`worker-build`) et la suite de preuves locales sont en cours
  d'exécution ; aucun résultat de campagne sur candidat gelé n'est enregistré ici.
- Preuves déjà acquises et consignées dans le RFC (tableau « Statut consolidé ») : cascade et
  relations one-way 115/115 ; cache de listes 15/15 ; suppression de relation 32/32, mise à
  jour 17/17, one-way 53/53, expansion en lecture 32/32 ; imbrication deux niveaux 28/28 ;
  attributs chiffrés 7/7 ; chiffrement différé et par lot 47/47 ; suppression de collection
  liée 23/23 ; politique d'envoi Storage 10 preuves ; livraison Messaging 7 preuves ; GraphQL
  22/22 ; compression Storage 11 preuves ; ordre des destinataires Messaging (Miniflare) ;
  attributs spatiaux et index 28/28 ; realtime admin et impersonation 3/3 candidate-only.
- Non prouvé à ce stade : la campagne finale de la section 3 du RFC (candidat gelé, parité
  A/B, charge, restauration), le déploiement Cloudflare et le bundle console. Ces éléments ne
  doivent pas être présentés comme exécutés.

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
  scénarios croisés ne peuvent pas être exécutés et la campagne A/B n'a pas été lancée ; les
  preuves candidate-only, D1 et Miniflare sont la limite vérifiable ici.
- **Déploiement Cloudflare** : les identifiants et les ressources distantes sont absents. La
  publication et la campagne sur le réseau réel n'ont pas été exécutées.
- **Console** : `apps/console` est le projet Bun/TanStack de référence. Bun n'est pas installé et
  les dépendances réseau manquent ; le bundle frontend n'est pas reconstruit ici. Le Worker sert
  les redirections et les API console.

## Sécurité

L’audit statique [`security-review.md`](security-review.md) a confirmé une faille critique
d’autorisation VCS en mode admin (tout compte console pouvait atteindre les installations d’un
autre projet), une clé de chiffrement Storage qui acceptait le placeholder livré, et une
vérification SigV4 S3 qui rejetait toute signature valide. Ces trois défauts sont corrigés dans
l’arbre :

- le mode admin VCS vérifie désormais `project::GRANTED` avant toute lecture ou écriture
  (`crates/fullboard/worker/src/vcs.rs:435-480`) ;
- le chiffrement Storage rejette `your-secret-key` comme le fait déjà `auth_secrets.rs:35`
  (`crates/fullboard/worker/src/storage/files/encryption.rs:103`) ;
- SigV4 compare des signatures hexadécimales de même longueur, avec des vecteurs de test
  (`crates/fullboard/worker/src/s3/auth.rs:132,168-169,557`).

Les autres constats de l’audit restent suivis : la vérification statique
[`security-verification.md`](security-verification.md) classe 14 constats corrigés, 3 partiels
(capture avatar, en-têtes S3, limite de débit avatar) et 3 ouverts (résolution DNS des sorties,
identifiants de migration dans les GET, détail d’erreur de capture). La preuve d’exécution reste
partielle : la preuve Storage couvre 12 scénarios, dont le rejet du placeholder ; SigV4 attend une
revérification d’exécution ; aucune campagne A/B n’a tourné. La migration n’est pas déclarée
terminée.

## Limites connues

- `zstd` reste en 501 faute de codec natif ; l'antivirus est désactivé et le prouve.
- Le courriel est envoyé par la liaison `AUTH_EMAIL` sans file centrale ; le planificateur ne fait
  qu'un recensement des envois en attente.
- Les captures d'écran et le renouvellement de certificats dépendent d'un service edge absent ;
  l'expiration est signalée, l'émission n'est pas inventée.
- Les certificats, domaines, files Cloudflare, la console frontend et la parité A/B exigent des
  ressources ou des identifiants absents de cette machine.
- Workers Logs/traces et la file de rebut sont déclarés dans `wrangler.toml`, mais la persistance
  exige un plan payant et les files n'existent pas encore ; voir [`observability.md`](observability.md).
- Le déploiement `wrangler.toml` reste une configuration locale (noms `-local`, identifiant D1
  factice, aucune route d'entrée) ; voir [`deployment.md`](deployment.md).