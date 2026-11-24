# État de la migration Rust/Cloudflare

Instantané de la branche `work/migration-rust-cloudflare`, HEAD `1cfa019f8f` au
rafraîchissement du 24 novembre 2026 (23:29 UTC), arbre en cours d'édition. La
référence Appwrite reste le commit
`f5ceb0b92ad128b13f81110b85f63d044d426654`.

Ce document est le point de situation ; [`README.md`](README.md) indexe les 45 documents
de premier niveau de `docs/` (le corpus `docs/references/` est hors index). Les compteurs
et numéros de ligne bougent avec l'arbre : les preuves et le code cités priment sur la
prose.

## Jeu de documents

Depuis le dernier instantané, 24 audits, plans et runbooks ont été ajoutés à l'index
(sécurité HTTP, uploads, SQL, pagination, concurrence, lint des migrations, rétention,
confidentialité, dépendances, protocole realtime, sauvegarde/restauration, charge, threat
model, vérification de sécurité, notes de version, qualité Console, correctifs Console,
provisioning, CI, exécution des tests, compatibilité API, gaps finaux, observabilité du
code, SBOM). Le jeu complet compte 45 fichiers :

| Groupe | Nombre | Documents |
|---|---:|---|
| État et architecture | 4 | [migration-status](migration-status.md), [architecture](architecture.md), [data-model](data-model.md), [final-gaps](final-gaps.md) |
| Surfaces et couverture | 9 | [api-mapping](api-mapping.md), [api-compatibility](api-compatibility.md), [console-api-coverage](console-api-coverage.md), [console-ui-coverage](console-ui-coverage.md), [sdk-api-coverage](sdk-api-coverage.md), [e2e-coverage](e2e-coverage.md), [config-coverage](config-coverage.md), [unit-test-coverage](unit-test-coverage.md), [extension](extension.md) |
| Sécurité et correction | 10 | [security-review](security-review.md), [security-verification](security-verification.md), [threat-model](threat-model.md), [http-security](http-security.md), [upload-security](upload-security.md), [sql-safety](sql-safety.md), [error-consistency](error-consistency.md), [pagination](pagination.md), [concurrency](concurrency.md), [realtime-protocol](realtime-protocol.md) |
| Données et migrations | 4 | [migration-lint](migration-lint.md), [retention](retention.md), [privacy](privacy.md), [data-import](data-import.md) |
| Opérations et performance | 10 | [deployment](deployment.md), [provisioning](provisioning.md), [operations](operations.md), [observability](observability.md), [observability-code](observability-code.md), [capacity](capacity.md), [performance](performance.md), [load-run](load-run.md), [backup-restore](backup-restore.md), [dependencies](dependencies.md) |
| Livraison, tests et Console | 7 | [ci](ci.md), [test-run](test-run.md), [local-campaign](local-campaign.md), [release-notes](release-notes.md), [sbom](sbom.md), [console-ui-quality](console-ui-quality.md), [console-fixes](console-fixes.md) |
| Hors périmètre migration | 1 | [releases](releases.md) |

Deux sujets demandés restent sans document : `candidate-freeze.md` et
`console-feature-parity.md`. L'audit i18n est couvert par
[`console-ui-quality.md`](console-ui-quality.md) §3 et les correctifs prioritaires hors i18n
par [`console-fixes.md`](console-fixes.md) ; il n'existe pas de plan de parité Console ni de
manifeste de candidat gelé.

## Registre

Le registre régénéré compte **1 510 contrats** (comptage du 24 novembre 2026 à 23:15 UTC) :

| État | Nombre | Part |
|---|---:|---:|
| `implemented_unverified` | 504 | 33,4 % |
| `partially_implemented` | 336 | 22,3 % |
| `requires_review` | 570 | 37,7 % |
| `discovered` | 91 | 6,0 % |
| `requires_resolution` | 8 | 0,5 % |
| `blocked` | 1 | 0,1 % |

Le registre a été régénéré depuis cet arbre avec le binaire construit hors cible ; les
états restants et leurs raisons sont détaillés dans
[`registry-final.md`](registry-final.md). Les modules de service cartographiés (avatars,
webhooks, vidéos, migrations, revues, notifications, usage, VCS, S3, alertes, mock, santé,
compte/utilisateurs/équipes, projet, stockage, messagerie, temps réel, calcul) sont classés
selon leur preuve de lot : `implemented_unverified` lorsqu'une preuve et un gestionnaire
existent, `partially_implemented` lorsqu'un 501 documenté subsiste (zstd et antivirus,
analyse des revues, captures d'écran, fournisseurs de migration, transcodage vidéo,
multipart S3, builds VCS/template, NTP de santé).

## Schéma D1

`crates/fullboard/worker/migrations` compte **126 fichiers au comptage de 23:29**, de
`0001_platform.sql` à `0140_compute_deployment_lookup.sql`. Les numéros `0102`, `0115`–`0117`
et `0120`–`0129` ne sont pas utilisés. La collision `0132` observée pendant le
rafraîchissement est résolue : les index de nettoyage sont passés en `0135`, et `0132` ne
nomme plus que `0132_record_search_index.sql`. Les derniers ajouts couvrent l'outbox
monotone (`0130`), l'intégrité puis la validation des relations (`0131`, `0134`), l'index
de recherche (`0132`), l'instantané de ligne précédente (`0133`), les index de nettoyage
(`0135`), l'enveloppe d'envoi Storage (`0136`), le Cron (`0137`), les schedules
(`0138`), les identifiants projet (`0139`) et l'index de recherche des déploiements
(`0140`).

La base locale est encore à `0099_list_cache.sql` : **99 appliquées, 27 en attente** sur
les 126 fichiers. L'audit [`migration-lint.md`](migration-lint.md) décrit un instantané de
116 fichiers (22:55) et doit être rejoué après le déplacement des index de nettoyage.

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
| Sécurité des modules portés | 20 constats vérifiés : 15 corrigés, 2 partiels, 3 ouverts (`security-verification.md`) |

Depuis cet instantané, l'arbre a aussi reçu le durcissement du cœur HTTP et de l'analyse des
plages d'envoi, les routes revues/repositories/rapports, les scénarios realtime edge et leur
CI, les sondes de santé D1/R2/Durable Object, la configuration Workers Logs/traces et file de
rebut, les migrations `0137`/`0138`, ainsi que le runner de campagne locale. Ces lots sont
présents dans le code ; seuls ceux du tableau ci-dessus ont une preuve de lot enregistrée.
Les 24 documents ajoutés ne remplacent pas les preuves de lot : `test-run` et `load-run`
consignent des exécutions partielles, les autres sont des audits statiques ou des runbooks.

## Vérification

- La vérification de types du Worker (`cargo +1.99.1 check --offline -p fullboard-worker`)
  passe sur l'instantané de référence (rejouée à 23:24 UTC, 45 avertissements, 0 erreur).
- [`test-run.md`](test-run.md) consigne une exécution réelle des crates de base le
  24 novembre (22:10–22:32 UTC) : **399 tests passés, 4 échecs** sur 403 cas.
  `utopia-validators` échoue 1 test sur 38, `utopia-image` 3 sur 36 ; `utopia-auth`,
  `utopia-locale`, `utopia-emails`, `utopia-domains`, `utopia-dsn`, `utopia-user-agent` et
  `php-std` passent ; `fullboard-migration` compile sans test.
- Le dernier run enregistré de [`local-campaign.md`](local-campaign.md) donne 39 preuves
  automatisées passées, 0 échec, 68 preuves manuelles non lancées et 3 seeds ignorés. Il
  porte sur un candidat en mouvement, pas sur un candidat gelé.
- [`sbom.md`](sbom.md) recense 569 composants (436 crates Cargo, 133 paquets npm) et
  123 migrations. Le bundle qu'il décrit a été construit à 20:49 UTC, avant l'arbre courant :
  il est marqué **STALE** et ses hashs ne sont pas une preuve de release.
- La construction finale (`worker-build`) et la suite de preuves locale sont **encore en
  cours d'exécution** ; aucun résultat de campagne sur candidat gelé n'est enregistré ici.
- Preuves déjà acquises et consignées dans le RFC (tableau « Statut consolidé ») : cascade et
  relations one-way 115/115 ; cache de listes 15/15 ; suppression de relation 32/32, mise à
  jour 17/17, one-way 53/53, expansion en lecture 32/32 ; imbrication deux niveaux 28/28 ;
  attributs chiffrés 7/7 ; chiffrement différé et par lot 47/47 ; suppression de collection
  liée 23/23 ; politique d'envoi Storage 10 preuves ; livraison Messaging 7 preuves ; GraphQL
  22/22 ; compression Storage 11 preuves ; ordre des destinataires Messaging (Miniflare) ;
  attributs spatiaux et index 28/28 ; realtime admin et impersonation 3/3 candidate-only.
- Non prouvé à ce stade : la campagne finale de la section 3 du RFC (candidat gelé, parité
  A/B, charge, restauration), le déploiement Cloudflare et le bundle console. Le workflow
  [`ci.md`](ci.md) construit et teste le Worker localement, mais ne prouve ni la parité ni le
  déploiement. Ces éléments ne doivent pas être présentés comme exécutés.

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

Chaque lot doit fournir sa preuve locale avant d'être compté comme vérifié. Les audits
statiques ci-dessous décrivent des risques du code présent ; ils ne remplacent pas ces
preuves.

## Risques confirmés par les audits

| Audit | Constat | Risque principal | État |
|---|---|---|---|
| [sql-safety](sql-safety.md) | 1 349 instructions SQL analysées, aucune injection ; 3 constats confirmés, 4 durcissements H1–H4 et des clés R2 non préfixées | import de migration qui écrit sous le projet du fichier source ; agrégats de santé lisibles avec une clé projet ; objet R2 orphelin après échec d'upload ; clés R2 non préfixées par projet | corriger avant gel ; aucune preuve runtime |
| [api-compatibility](api-compatibility.md) | 20 risques R1–R20 | les filtres `X-Appwrite-Response-Format` ne sont appliqués que sur 6 sites : 32 des 44 modèles versionnés gardent la forme 2.7.2 ; le générateur SDK épingle encore `1.8.0` ; 2 alias de relations manquent | risque client majeur ; à traiter avant de régénérer les SDK |
| [pagination](pagination.md) | 21 constats, 4 High, 10 Medium, 6 Low, 1 Low à vérifier, sur 82 routes à requêtes | documents de curseur du SDK PHP rejetés ; curseur absent en 404 au lieu de 400 ; schedules/transfers perdent filtres et ordre ; liste de profils vidéo sans recherche ni curseur | contrat de liste divergent ; corriger avant la campagne A/B |
| [concurrency](concurrency.md) | 20 constats : 0 High, 9 Medium, 11 Low | `platform_identity_emails` sans unicité au schéma ; refresh OAuth qui consomme le jeton avant le CAS D1 ; bail de build natif fixe à 120 s ; S3 met à jour ligne, total et GC dans des transactions séparées | correct sous l'hypothèse D1 mono-écrivain ; risque de portabilité |
| [migration-lint](migration-lint.md) | 10 risques principaux, dont 2 Critical ; 818 instructions rejouées sans erreur | écritures FTS qui balaient toute la table ; suppression de projet par cascade non bornée ; reconstruction `0130` de l'outbox ; édits de migrations déjà appliquées ; index de nettoyage manquants ; secret de transfert en clair | rejouer après le déplacement des index de nettoyage ; geler les fichiers appliqués |
| [retention](retention.md) | 44 entrées Cron, 15 risques principaux, tables sans borne | outbox à capacité nominale, `platform_vcs_jobs` et messages jamais purgés, artefacts vidéo R2 sans GC, données personnelles recopiées dans le journal, pas de table d'audit | risque de croissance D1 et de conformité |
| [privacy](privacy.md) | 52 tables à données personnelles, 25 à credentials, 9 canaux d'exposition, 24 constats dont 6 High | lectures admin renvoyant hashes de mot de passe et tokens OAuth d'autres utilisateurs ; entrées d'exécution en clair dans R2 ; SMTP/LDAP en clair ; journal d'événements recopiant le document complet ; suppression laissant device metadata et avatar | risque de conformité et de fuite ; à traiter avant exposition |
| [http-security](http-security.md) | 46 chemins de réponse, 8 Medium, 2 Low/Medium et 5 Low | HTTP non forcé en HTTPS ; domaines personnalisés et upgrades contournent le hook d'en-têtes ; cookies `SameSite=None` et `Domain=.<host>` ; pas de `no-store` par défaut ; origine MQTT non vérifiée ; préflight CORS permissif | durcissement à planifier avant déploiement |
| [upload-security](upload-security.md) | 20 constats, dont 3 High et 7 Medium | S3 lit le corps avant authentification ; S3 contourne MIME et assainissement SVG ; multipart stocke les chunks en clair avant chiffrement ; limites de taille basées sur `Content-Length` | traiter les 3 High avant d'exposer S3/multipart |
| [realtime-protocol](realtime-protocol.md) | 5 zones de divergence | révocation livrée avant l'événement qui la motive ; re-souscription qui saute le curseur ; console tail absent ; MQTT poussée seule, QoS 2 absent ; limites et close codes divergents | décisions produit à confirmer ; preuves candidate-only |
| [threat-model](threat-model.md) | actifs, acteurs, 10+ frontières, STRIDE | surfaces HTTP, sessions, console, realtime, MQTT, S3, Storage, compute, sorties | aucune revendication runtime ou edge vérifiée |

Les constats SQL, compatibilité API, pagination, concurrence et migrations sont les plus
structurants pour la campagne finale : ils touchent l'isolation des locataires, les contrats
SDK, les listes et la capacité D1. Aucun n'est prouvé corrigé par une exécution à ce stade.

## Sécurité

L'audit statique [`security-review.md`](security-review.md) avait confirmé une faille
critique d'autorisation VCS en mode admin (tout compte console pouvait atteindre les
installations d'un autre projet), une clé de chiffrement Storage qui acceptait le
placeholder livré, et une vérification SigV4 S3 qui rejetait toute signature valide. Ces
trois défauts sont corrigés dans l'arbre :

- le mode admin VCS vérifie désormais `project::GRANTED` avant toute lecture ou écriture
  (`crates/fullboard/worker/src/vcs.rs:435-480`) ;
- le chiffrement Storage rejette `your-secret-key` comme le fait déjà `auth_secrets.rs:35`
  (`crates/fullboard/worker/src/storage/files/encryption.rs:103`) ;
- SigV4 compare des signatures hexadécimales de même longueur, avec des vecteurs de test
  (`crates/fullboard/worker/src/s3/auth.rs:132,168-169,557`).

[`security-verification.md`](security-verification.md) a revu 20 constats :
**15 corrigés, 2 partiels, 3 ouverts**.

- **Partiels** : capture avatar et SSRF de sous-ressources, redirects et plafond de débit
  (constat 4, High conditionnel) ; quota et budget de décodage avatar sans plafond de
  concurrence ni cache (constat 17, Low).
- **Ouverts** : résolution DNS et épinglage des destinations sortantes (constat 10,
  Medium conditionnel) ; identifiants de fournisseur de migration lus dans les query strings
  GET (constat 18, Low) ; texte d'erreur brut de la capture renvoyé à l'appelant
  (constat 19, Low).
- **Résiduels bas** : export de migration en clair si la clé a été retirée après création du
  bucket ; prédicat de session VCS inline plus faible que `project::GRANTED` ; verrou de
  receipt limité au projet ; livraison webhook dépendante du Cron et budget dépassable d'un
  envoi ; flux Bitbucket sans PKCE.

Les audits postérieurs ajoutent des constats non soldés : [`upload-security.md`](upload-security.md)
(3 High, 7 Medium), [`http-security.md`](http-security.md) (8 Medium),
[`sql-safety.md`](sql-safety.md) (3 confirmés, H1–H4), [`privacy.md`](privacy.md),
la rétention et le modèle de menace.
La preuve d'exécution reste partielle : la preuve Storage couvre 12 scénarios, dont le rejet
du placeholder ; SigV4, VCS, avatars, webhooks et migrations attendent une revérification
d'exécution ; aucune campagne A/B n'a tourné. La migration n'est pas déclarée terminée.

## Blocages externes

- **Parité A/B** : PHP, Composer, les bases et Docker ne sont pas installés sur cette machine.
  Les scénarios croisés ne peuvent pas être exécutés et la campagne A/B n'a pas été lancée ;
  les preuves candidate-only, D1 et Miniflare sont la limite vérifiable ici.
- **Déploiement Cloudflare** : les identifiants et les ressources distantes sont absents.
  `wrangler.toml` reste local (`-local`, identifiant D1 factice, aucune route d'entrée) ;
  [`provisioning.md`](provisioning.md) n'a été validé qu'en `--check` et `--dry-run`, jamais
  appliqué. La publication et la campagne sur le réseau réel n'ont pas été exécutées.
- **Console** : `apps/console` est le projet Bun/TanStack de référence. Bun n'est pas installé
  et les dépendances réseau manquent ; le bundle frontend n'est pas reconstruit ici. Les
  correctifs de [`console-fixes.md`](console-fixes.md) sont des changements source non
  construits ni testés au navigateur. Le Worker sert les redirections et les API console.
- **Intégrations externes** : service navigateur/capture, edge de certificats, fournisseurs
  OAuth/VCS/revue, vérification de mots de passe compromis, SMTP/SMS/FCM/APNs et Email
  Sending exigent des comptes, des secrets et des homologues locaux absents.
- **Preuves de sécurité et de charge** : les correctifs VCS/S3/Storage et les constats
  upload/HTTP non soldés doivent être revus puis rejoués sur une instance jetable ; les campagnes
  [`load-run.md`](load-run.md) `nominal`/`peak`/`noisy` n'ont pas tourné. Un correctif statique
  n'est pas un correctif vérifié.
- **Candidat gelé** : aucun manifeste `candidate-freeze.md` n'existe ; la campagne finale ne
  peut pas être reproductible tant que commit, hash d'arbre, hash agrégé des migrations et
  liste de scénarios ne sont pas figés.

## Limites connues

- `zstd` reste en 501 faute de codec natif ; l'antivirus est désactivé et le prouve.
- Le courriel est envoyé par la liaison `AUTH_EMAIL` sans file centrale ; le planificateur ne
  fait qu'un recensement des envois en attente. Les réglages SMTP de projet ne sont pas
  utilisés ([`final-gaps.md`](final-gaps.md) A2).
- LDAP reste un stub qui répond 501 (A1) ; les schedules de projet écrivent des lignes
  qu'aucun worker ne consomme (A3).
- 22 routes revue/proxy/usage/organisation/console/advisor n'ont pas de compteur d'abus (A4).
- Les captures d'écran et le renouvellement de certificats dépendent d'un service edge absent ;
  l'expiration est signalée, l'émission n'est pas inventée.
- La recherche plein texte et les filtres géographiques sont en cours dans l'arbre ; leur
  preuve n'est pas enregistrée.
- Les certificats, domaines, files Cloudflare, la console frontend et la parité A/B exigent des
  ressources ou des identifiants absents de cette machine.
- Workers Logs/traces et la file de rebut sont déclarés dans `wrangler.toml`, mais la persistance
  exige un plan payant et les files n'existent pas encore ; voir [`observability.md`](observability.md).
- Le déploiement `wrangler.toml` reste une configuration locale (noms `-local`, identifiant D1
  factice, aucune route d'entrée) ; voir [`deployment.md`](deployment.md).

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
`worker-build` à la fois. La campagne candidate complète se lance avec
`crates/fullboard/migration/run-local-campaign.sh` ; voir [`local-campaign.md`](local-campaign.md).

## Commandes opérationnelles

`fullboard-migration` expose `queue-count-*`, `queue-retry`, `maintenance`, `stats-resources`,
`usage-setup`, `vars` et `doctor` contre un état local Wrangler/D1. Voir
[`ops.rs`](../crates/fullboard/migration/src/ops.rs) et le RFC.

## Audits de couverture

- Route-level : [`final-gaps.md`](final-gaps.md) §1 compte **851 déclarations HTTP de
  référence, toutes avec un bras de dispatch et un handler (100 %)**. Les 15 routes manquantes
  d'[`api-mapping.md`](api-mapping.md) et les sections manquantes des audits Console ont été
  implémentées après leurs instantanés.
- Console : 967 / 1 011 appels servis (95,6 %), 44 manquants, 554 surfaces Cloud-only à
  l'audit. Détail dans [`console-api-coverage.md`](console-api-coverage.md) ; ces 44 appels
  sont périmés selon `final-gaps` §7.
- SDK : 789 méthodes verrouillées. Le décompte de 758/789 et les 26 méthodes manquantes
  proviennent d'instantanés antérieurs ; `final-gaps` §7 les déclare périmés, aucune route SDK
  ne manque au niveau dispatch. Une parité comportementale n'est pas prouvée pour autant.
- Configuration : chaque catalogue `app/config` consommé est couvert par une preuve ; les trois
  écarts suivis (`rows.read`, `documents.read`, extension `.war`) ont été corrigés dans l'arbre
  selon `final-gaps` §7. Détail dans [`config-coverage.md`](config-coverage.md).
- E2E : 18 services partiels, 4 couverts par preuve seule, 13 sans scénario dédié à l'audit ;
  certaines lignes ont depuis reçu des routes (schedules, templates, MFA/passkeys). Détail dans
  [`e2e-coverage.md`](e2e-coverage.md).
- Les priorités restantes sont listées dans [`final-gaps.md`](final-gaps.md) §8 (top 20) et dans
  le RFC.