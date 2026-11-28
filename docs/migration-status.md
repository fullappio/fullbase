# État de la migration Rust/Cloudflare

> **Point au 27 novembre 2026 — candidat final `3dcefc20ea`.**
>
> - **Gel :** candidat gelé et vérifié (`freeze-candidate`, `verify-candidate`, `check-candidate`
>   à 0), 145 artefacts, 132 migrations, bundle SHA-256 `60fbacaf…bff75`
>   ([`candidate-freeze.md`](candidate-freeze.md)).
> - **Parité A/B contre la référence** (`f5ceb0b9`, exécutée localement) : **3 002 scénarios sur
>   3 023**, 110 manifestes sur 124 entièrement verts. Les 21 écarts restants sont tous
>   volontaires : 16 bugs de la référence non recopiés (décision 11) et 5 choix du propriétaire
>   (SVG, SMTP, rotation immédiate des variables de site) ([`ab-parity.md`](ab-parity.md) §22).
> - **Décisions produit :** dix écarts tranchés par le propriétaire
>   ([`product-decisions.md`](product-decisions.md)).
> - **Preuves candidat :** tests unitaires Worker 285/285 et migration 113/113 ; campagne locale
>   de preuves verte après correction de trois attentes périmées ; captures Console 33/33
>   contre le Worker local.
> - **Production :** API https://fullboard.mbza.workers.dev et Console
>   https://fullboard-console.mbza.workers.dev, déployées sur le compte Mabza avec le bundle gelé
>   ([`production-deployment.md`](production-deployment.md)). Non configurés par décision : envoi
>   d'e-mails, domaine personnalisé.
>
> **Point au 28 novembre 2026 — production `cf56f78aa5` (stockage par projet).**
>
> - **Stockage par projet :** chaque nouveau projet a son propre magasin SQLite (Durable Object
>   `ProjectStore`) ; ses requêtes s'exécutent dans le Worker et seul son SQL atteint le magasin.
>   Lectures sur 4 à 16 répliques sous bail (lectures linéarisables), realtime dans un objet
>   `ProjectRealtime` par projet ([`per-project-storage.md`](per-project-storage.md) §5–§8).
> - **Charge, un seul projet (k6, mélange complet) :** sans erreur jusqu'à ~614 req/s avec
>   16 répliques, contre ~140 req/s le matin ; écritures seules ~230/s par projet, borne des
>   écritures durables d'un Durable Object ([`production-tests.md`](production-tests.md) §5.8).
>   Le mode « session » (modèle D1) est codé et prouvé mais désactivé : il n'a pas relevé le
>   plafond du mélange.
> - **Validation sur la version déployée :** fumée API 86/86, parcours Console 6/6 avec
>   33 captures (`/tmp/opencode/prod-final3-1709/console/`), rapports k6 en capture
>   (`/tmp/opencode/k6-shots/`).
> - **Migrations D1 :** 136 fichiers (0205 : séquence des lignes indexée).
> - **Domaines et e-mails (28 novembre, décision du propriétaire) :** API `https://api.mabza.dev`,
>   Console `https://console.mabza.dev`, e-mails depuis `no-reply@mabza.dev` (Cloudflare Email
>   Service) ; fumée API 86/86, parcours Console 6/6 sur les nouveaux domaines, un e-mail de
>   récupération envoyé ([`production-deployment.md`](production-deployment.md)).
> - **Limite assumée :** ~614 req/s et ~230 écritures/s par table pour un seul projet ; le
>   découpage des tables a été proposé et décliné par le propriétaire (LIM-94).
>
> **Migration déclarée terminée par le propriétaire le 28 novembre 2026.** Trois points restent
> hors périmètre par décision : le découpage des tables (décliné), le mode de cohérence
> « session » et l'ajustement automatique des répliques (codés et prouvés, désactivés car moins
> performants à la mesure).
>
> Le reste de ce document est un instantané antérieur (25 novembre) conservé pour l'historique.

Instantané de la branche `work/migration-rust-cloudflare`, HEAD `2bef6fc8cd`, au
**25 novembre 2026, 00:45 UTC**. L'arbre de travail est plus avancé et non propre
(45 fichiers suivis modifiés, 5 chemins non suivis au relevé) ; les compteurs
ci-dessous décrivent le commit. La référence Appwrite reste le commit
`f5ceb0b92ad128b13f81110b85f63d044d426654`, et la branche porte **286 commits**
depuis ce point.

Ce document est le point de situation ; [`README.md`](README.md) indexe 45 des 55
documents Markdown de premier niveau de `docs/` (le corpus `docs/references/` est
hors index). Les compteurs et numéros de ligne bougent avec l'arbre : les preuves et
le code cités priment sur la prose.

**Corrections apportées par ce rafraîchissement.** Les compteurs 116/123/126
migrations et les états de registre antérieurs (99/720/570/112, puis 504/336/570/91)
sont retirés : le registre est relu à 1 510 contrats et 551/343/570/37/8/1, et le
répertoire de migrations à 129 fichiers, dont le doublon `0141`. La base D1 locale « 99 appliquées » n'existe plus dans
l'arbre (`.wrangler/state` est absent) ; le fait est remplacé par l'état réel des
répertoires de preuve. Les constats de sécurité passent à **16 corrigés,
4 partiels, 0 ouvert**, conformément à [`security-verification.md`](security-verification.md).
Les schedules de projet ne sont plus « non consommés » : `workers/schedules.rs` les
traite. La recherche et les filtres géographiques ne sont plus décrits comme « en
cours » : le compilateur D1 les traduit, sans preuve de lot ni comparaison.

## Jeu de documents

Le jeu compte **55 fichiers Markdown de premier niveau**. L'index de
[`README.md`](README.md) en couvre 45 ; les dix autres sont `README.md` lui-même,
`backup-drill`, `console-cloud-parity`, `console-feature-gaps`, `console-i18n-fixes`,
`final-report`, `harness-validation`, `known-limitations`, `media-import` et
`registry-final`.

| Groupe | Nombre | Documents |
|---|---:|---|
| État et architecture | 4 | [migration-status](migration-status.md), [architecture](architecture.md), [data-model](data-model.md), [final-gaps](final-gaps.md) |
| Surfaces et couverture | 9 | [api-mapping](api-mapping.md), [api-compatibility](api-compatibility.md), [console-api-coverage](console-api-coverage.md), [console-ui-coverage](console-ui-coverage.md), [sdk-api-coverage](sdk-api-coverage.md), [e2e-coverage](e2e-coverage.md), [config-coverage](config-coverage.md), [unit-test-coverage](unit-test-coverage.md), [extension](extension.md) |
| Sécurité et correction | 10 | [security-review](security-review.md), [security-verification](security-verification.md), [threat-model](threat-model.md), [http-security](http-security.md), [upload-security](upload-security.md), [sql-safety](sql-safety.md), [error-consistency](error-consistency.md), [pagination](pagination.md), [concurrency](concurrency.md), [realtime-protocol](realtime-protocol.md) |
| Données et migrations | 4 | [migration-lint](migration-lint.md), [retention](retention.md), [privacy](privacy.md), [data-import](data-import.md) |
| Opérations et performance | 10 | [deployment](deployment.md), [provisioning](provisioning.md), [operations](operations.md), [observability](observability.md), [observability-code](observability-code.md), [capacity](capacity.md), [performance](performance.md), [load-run](load-run.md), [backup-restore](backup-restore.md), [dependencies](dependencies.md) |
| Livraison, tests et Console | 7 | [ci](ci.md), [test-run](test-run.md), [local-campaign](local-campaign.md), [release-notes](release-notes.md), [sbom](sbom.md), [console-ui-quality](console-ui-quality.md), [console-fixes](console-fixes.md) |
| Hors périmètre migration | 1 | [releases](releases.md) |

Deux sujets demandés restent sans document dédié : `candidate-freeze.md` et
`console-feature-parity.md`. L'audit i18n est couvert par
[`console-ui-quality.md`](console-ui-quality.md) §3 et les correctifs prioritaires hors i18n
par [`console-fixes.md`](console-fixes.md) ; il n'existe pas de plan de parité Console ni de
manifeste de candidat gelé.

## Registre

Le registre régénéré le 25 novembre 2026 à 00:08 UTC avec le binaire construit hors cible
compte **1 510 contrats** :

| État | Nombre | Part |
|---|---:|---:|
| `implemented_unverified` | 551 | 36,5 % |
| `partially_implemented` | 343 | 22,7 % |
| `requires_review` | 570 | 37,7 % |
| `discovered` | 37 | 2,5 % |
| `requires_resolution` | 8 | 0,5 % |
| `blocked` | 1 | 0,1 % |

```sh
CARGO_TARGET_DIR=/tmp/opencode/registry-target \
  cargo +1.99.1 build -p fullboard-migration --offline
/tmp/opencode/registry-target/debug/fullboard-migration contracts \
  > /tmp/opencode/contracts-current.jsonl
```

Le résultat correspond à l'instantané de [`registry-final.md`](registry-final.md)
(25 novembre 2026, 00:08 UTC). La table par module de ce document
somme exactement 551/343/570/37/8/1 pour 1 510 lignes, et le seul contrat `blocked` est
`GET /v1/health/time` (dérive d'horloge contre un serveur NTP UDP externe, inaccessible
depuis un Worker).

`implemented_unverified` signifie qu'un gestionnaire et une preuve locale existent, pas que
la parité avec la référence PHP est mesurée. Les modules de service cartographiés (avatars,
webhooks, vidéos, migrations, revues, notifications, usage, VCS, S3, alertes, mock, santé,
compte/utilisateurs/équipes, projet, stockage, messagerie, temps réel, calcul) sont classés
selon leur preuve de lot : `implemented_unverified` lorsqu'une preuve et un gestionnaire
existent, `partially_implemented` lorsqu'un 501 documenté subsiste (zstd et antivirus,
analyse des revues, captures d'écran, fournisseurs de migration, transcodage vidéo,
builds VCS/template, NTP de santé). Le multipart S3 n'est plus un 501 : `s3/multipart.rs`
et la migration `0113_s3.sql` le portent, et `s3-gateway-proof.mjs` l'exerce ; seuls le
tagging, le versioning et les sous-ressources non modélisées restent refusés.

## Schéma D1

`crates/fullboard/worker/migrations` compte **129 fichiers** au commit, de
`0001_platform.sql` à `0142_sql_hot_path_indexes.sql`. Les numéros `0102`,
`0115`–`0117`, `0120`–`0129` et `0141` ne sont pas utilisés (15 numéros absents) ; `0113`
et `0135` existent, et `0132` ne nomme plus que `0132_record_search_index.sql`. Les
derniers ajouts sont l'outbox monotone (`0130`), l'intégrité puis la validation des
relations (`0131`, `0134`), l'index de recherche (`0132`), l'instantané de ligne précédente
(`0133`), les index de nettoyage (`0135`), l'enveloppe d'envoi Storage (`0136`), le Cron
(`0137`), les schedules (`0138`), les identifiants projet (`0139`), l'index de recherche
des déploiements (`0140`), les index de chemin chaud SQL (`0142`), les clés de compte
(`0143`), les secrets de métadonnées projet (`0144`), la rétention (`0145`) et les
événements de jobs (`0200`).

**Replay vert.** `migrations-replay-proof.mjs` passe **22/22** sur les 131 fichiers :
233 tables, 183 déclencheurs, 22 vues et 224 index explicites. Les anciens doublons
`0141` ont été renumérotés en `0144_project_metadata_secrets` et `0145_retention`, et
`0141_jobs_events` en `0200_jobs_events`, ce qui rend la numérotation unique.

**État local.** Le dépôt ne contient plus de base locale : `.wrangler/` n'abrite que
`cache/cf.json`, sans `state/`. Un état à 99 migrations appliquées (`0099_list_cache.sql`)
subsiste uniquement hors dépôt, dans `/tmp/opencode/wrangler-state` ; il est périmé face
aux 131 fichiers. Les instantanés 116 et 123 fichiers de
[`migration-lint.md`](migration-lint.md) et de [`sbom.md`](sbom.md) décrivent des arbres
antérieurs.

## Lots déjà commités

| Domaine | Preuve |
|---|---|
| Cache de listes | `database-list-cache.json` 15/15, preuve D1 |
| Relations : suppression, mise à jour, one-way, expansion, cascade, imbrication | 32/32, 17/17, 53/53, 32/32, 115/115, 28/28 |
| Chiffrement immédiat, différé et par lot | 7/7, 47/47 |
| Suppression de collection liée | 23/23, preuve D1 |
| Politique d'envoi Storage | 10 preuves Miniflare |
| Compression gzip Storage | 11 preuves Miniflare |
| ACL, jetons, chiffrement Storage, passerelle S3 | 9 / 8 / 12 / 20 preuves Miniflare |
| Livraison Messaging et ordre global des destinataires | 8 preuves Miniflare, preuve de séquence |
| GraphQL | 22/22 |
| Attributs spatiaux et index fulltext/spatial/trigram | 28/28, preuve D1 |
| Realtime admin et impersonation | 3/3 candidate-only |
| Temps réel : bords | 33/33 (dernier run enregistré) |
| Tâches planifiées D1/R2 | 11/11 Miniflare |
| Runtimes et spécifications | 15/15 Miniflare |
| Sécurité des modules portés | 20 constats vérifiés : **16 corrigés, 4 partiels, 0 ouvert** ([`security-verification.md`](security-verification.md)) |

Les comptes de scénarios sont ceux imprimés lors du dernier run enregistré de chaque
preuve ; ce rafraîchissement ne les a pas rejoués. Les preuves de service (avatars,
webhooks, vidéos, migrations, revues, notifications/usage, VCS, alertes, mock, embeddings,
santé, opérations) existent sous `crates/fullboard/migration/fixtures/*-proof.*` et
motivent les bascules du registre, sans comparaison A/B.

Derniers commits depuis l'instantané précédent (`1cfa019f8f`) : `124ce5c508`
(compatibilité de format de réponse et correctifs de service), `2c71ca4376` (migration
`0113_s3`, compute, stockage, S3, routes projet), `bf8833c015` (requêtes de bases, API
migrations, sauvegardes), `876d5ed381` (CLI opérationnelle, plans de couverture et
Console), `dba2464479` (derniers correctifs Worker et documents), `533b2fd54e` (scénarios
de parité et durcissement des sessions), puis la série du 25 novembre : `7c6af4da80` et
`2c30e55b20` (proxy, connexion OAuth, envois compute), `504688b100` (parité realtime et
contrôles), `30448652ac` (imports d'identité, parité realtime), `2bef6fc8cd` (reprise de
compte, jetons Storage, progrès d'audit). Les lots correspondants sont dans le code ;
seuls ceux du tableau ci-dessus ont un compte de preuve enregistré.

## Vérification

- La vérification de types du Worker (`cargo +1.99.1 check --offline -p fullboard-worker`)
  est **verte** sur l'arbre courant (`edc2cb675d` puis correctifs de preuve) : sortie 0,
  145 avertissements, 0 erreur.
- Le bundle Worker a été reconstruit avec succès : `worker-build` sortie 0 à 20:17,
  `index_bg.wasm` de 30 435 370 octets (SHA-256 `9a2347c2…`).
- La suite de preuves sans bundle (`run-proofs.mjs --check-sql`) passe : **19 passées,
  0 échec**, 67 vérifications SQL statiques, 77 preuves avec bundle remises à la campagne.
- La campagne locale complète final13 (172 entrées, rafraîchie le 25 novembre à 20:35 UTC)
  donne **88 preuves automatisées passées, 0 échec, 81 manuelles et 3 seeds**, sortie 0.
  Détail et historique des échecs dans [`proof-run-final.md`](proof-run-final.md).
- Le candidat est **gelé et vérifié** : 144 artefacts, bundle SHA-256 `9a2347c2…`
  (30 435 370 octets), 131 migrations, `verify-candidate` et `check-candidate` sortent 0.
  Voir [`candidate-freeze.md`](candidate-freeze.md).
- [`test-run.md`](test-run.md) consigne une exécution réelle des crates de base le
  24 novembre (22:10–22:32 UTC) : **399 tests passés, 4 échecs** sur 403 cas. Ces quatre
  échecs sont périmés : au 25 novembre, `utopia-validators` passe **46/46** et
  `utopia-image` passe ses tests unitaires et ses doctests ; les autres crates restent au
  relevé du 24 novembre.
- Le dernier run enregistré de [`local-campaign.md`](local-campaign.md) donne 39 preuves
  automatisées passées, 0 échec, 68 preuves manuelles non lancées et 3 seeds ignorés. Il
  porte sur un candidat en mouvement, pas sur un candidat gelé.
- Le replay des **131 migrations** passe (`migrations-replay-proof.mjs`, 22 scénarios) :
  131/131 appliquées, 233 tables, 183 triggers, 22 vues, 224 index. Les anciens doublons
  `0141` ont été renumérotés en `0144_project_metadata_secrets`, `0145_retention` et
  `0200_jobs_events` ; le dernier fichier est `0200_jobs_events.sql`.
- [`sbom.md`](sbom.md) recense 569 composants (436 crates Cargo, 133 paquets npm) et
  **123 migrations** ; la fixture de replay et le répertoire en comptent 131. Le bundle
  qu'il décrit a été construit à 20:49 UTC et les fichiers sur disque n'ont pas changé
  depuis : il est marqué **STALE** et ses hashs ne sont pas une preuve de release.
- La construction finale (`worker-build`) et la campagne sur candidat gelé ne sont pas
  terminées ; aucun digest de bundle ne décrit l'arbre courant.
- Preuves déjà acquises et consignées dans le RFC (tableau « Lots déjà commités ») :
  cascade et relations one-way 115/115 ; cache de listes 15/15 ; suppression de relation
  32/32, mise à jour 17/17, one-way 53/53, expansion en lecture 32/32 ; imbrication deux
  niveaux 28/28 ; attributs chiffrés 7/7 ; chiffrement différé et par lot 47/47 ;
  suppression de collection liée 23/23 ; politique d'envoi Storage 10 preuves ; livraison
  Messaging 7–8 preuves ; GraphQL 22/22 ; compression Storage 11 preuves ; ordre des
  destinataires Messaging (Miniflare) ; attributs spatiaux et index 28/28 ; realtime admin
  et impersonation 3/3 candidate-only.
- Non prouvé à ce stade : la campagne finale de la section 3 du RFC (candidat gelé, parité
  A/B, charge, restauration), le déploiement Cloudflare et le bundle console. Le workflow
  [`ci.md`](ci.md) construit et teste le Worker localement, mais ne prouve ni la parité ni le
  déploiement. Ces éléments ne doivent pas être présentés comme exécutés.

## État du portage par domaine

Le Worker compte 32 modules sous `crates/fullboard/worker/src` (`account`, `alerts`,
`auth_secrets`, `avatars`, `catalog_writes`, `compute_builds`, `compute_runtime`, `console`,
`graphql`, `messaging`, `migrations`, `mqtt`, `notifications`, `oauth2_mock`,
`observability`, `oidc_mock`, `permissions`, `project`, `realtime`, `records`, `reviews`,
`s3`, `schema_writes`, `session`, `static_sites`, `storage`, `teams`, `transactions`,
`vcs`, `videos`, `webhooks`, `workers`) et 57 fichiers `.rs` à la racine de `src`.

- santé complète (`health.rs`) et sondes locales ;
- enregistrements : recherche plein texte indexée, filtres géographiques et distances
  compilés en SQL, agrégats, distinct, `join`/`innerJoin` ; `regex`, `orderRandom`,
  `leftJoin`/jointures externes et `groupByTimeBucket` restent en 501 ;
- compte, utilisateurs serveur, équipes, téléphone et LDAP (stub 501) ;
- avatars, webhooks signés, chiffrement des objets Storage ;
- vidéos, migrations, revues/advisor, notifications, usage, VCS, S3, alertes/moniteurs, mock ;
- console admin, fonctions/sites à l'exécution, sites statiques, runtimes ;
- présence et MQTT, tâches planifiées et nettoyages, y compris les schedules de projet
  consommés par `workers/schedules.rs` ;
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
| [migration-lint](migration-lint.md) | 10 risques principaux, dont 2 Critical ; 818 instructions rejouées sans erreur | écritures FTS qui balaient toute la table ; suppression de projet par cascade non bornée ; reconstruction `0130` de l'outbox ; édits de migrations déjà appliquées ; index de nettoyage manquants ; secret de transfert en clair | instantané à 116 fichiers ; rejouer sur les 129 fichiers avant de geler |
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
**16 corrigés, 4 partiels, 0 ouvert**.

- **Partiels** : capture avatar et SSRF de sous-ressources, redirects et plafond de débit
  (constat 4, High conditionnel) ; prédicat de session VCS `$permissions` plus faible que
  `project::GRANTED` (constat 7, Medium) ; résolution DNS et épinglage des destinations
  sortantes (constat 10, Medium conditionnel — `outbound.rs` n'est branché que pour les
  migrations) ; quota et budget de décodage avatar sans plafond de concurrence ni cache
  (constat 17, Low).
- **Corrigés avec réserve d'exécution** : SigV4 (constat 3, « runtime pending ») et
  redirections VCS / `exp` du receipt (constat 9, receipt non testé).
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
d'exécution ; la première campagne A/B seedée a tourné le 2026-11-26 (722 scénarios passants
sur 2 517 enregistrés) mais la parité complète n'est pas acquise. La migration n'est pas
déclarée terminée.

## Blocages externes

- **Parité A/B** : Docker 29.1.3, Compose 2.40.3, PHP 8.5.13 et Composer 2.7.1 sont installés,
  l'image de référence `appwrite-parity:f5ceb0b9` est construite et le runner
  [`run-ab-parity.sh`](../crates/fullboard/migration/run-ab-parity.sh) s'exécute. Le seeder de
  référence livré charge projets, équipes et utilisateurs ; les bases, collections,
  enregistrements, objets Storage, lignes de messagerie, ressources compute et journaux de
  site n'ont pas encore d'adaptateur de référence. Voir [`ab-parity.md`](ab-parity.md) §9
  pour le rapport, les correctifs trouvés et les écarts mesurés.
- **Gel du candidat** : le candidat est gelé à `90911045e8` avec `freeze-candidate`,
  `verify-candidate` et `check-candidate` verts ; le bundle mesure 30 440 048 octets. HEAD
  porte des commits de documentation supplémentaires, donc la vérification doit tourner dans
  un worktree à la révision gelée.
- **Déploiement Cloudflare** : les identifiants et les ressources distantes sont absents.
  `wrangler.toml` reste local (`workers_dev = false`, `preview_urls = false`, identifiant D1
  nul, buckets et files `-local`, aucune route d'entrée) ; [`provisioning.md`](provisioning.md)
  n'a été validé qu'en `--check` et `--dry-run`, jamais appliqué. La publication et la
  campagne sur le réseau réel n'ont pas été exécutées.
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

## Limites connues

- `zstd` reste en 501 faute de codec natif ; l'antivirus est désactivé et le prouve.
- Le courriel est envoyé par la liaison `AUTH_EMAIL` sans file centrale ; le planificateur ne
  fait qu'un recensement des envois en attente. Les réglages SMTP de projet ne sont pas
  utilisés ([`final-gaps.md`](final-gaps.md) A2).
- LDAP reste un stub qui répond 501 (A1). Les schedules de projet sont en revanche consommés
  par `workers/schedules.rs` ; l'affirmation A3 de `final-gaps` est périmée.
- 22 routes revue/proxy/usage/organisation/console/advisor n'ont pas de compteur d'abus (A4).
- Les captures d'écran et le renouvellement de certificats dépendent d'un service edge absent ;
  l'expiration est signalée, l'émission n'est pas inventée.
- La recherche et les filtres géographiques sont compilés en SQL, mais aucune preuve de lot ni
  comparaison avec la référence ne les couvre ; `regex`, `orderRandom`, `leftJoin` et
  `groupByTimeBucket` restent en 501.
- Les certificats, domaines, files Cloudflare, la console frontend et la parité A/B exigent des
  ressources ou des identifiants absents de cette machine.
- Workers Logs/traces et la file de rebut sont déclarés dans `wrangler.toml`, mais la persistance
  exige un plan payant et les files n'existent pas encore ; voir [`observability.md`](observability.md).
- Le déploiement `wrangler.toml` reste une configuration locale (noms `-local`, identifiant D1
  nul, aucune route d'entrée) ; voir [`deployment.md`](deployment.md).

## Reproduction locale

```sh
cargo +1.99.1 build --locked --offline -p fullboard-migration
cargo +1.99.1 test -p utopia-auth -p utopia-validators -p utopia-image -p utopia-locale --offline
node crates/fullboard/migration/fixtures/migrations-replay-proof.mjs
cd crates/fullboard/worker
RUSTUP_TOOLCHAIN=1.99.1 CARGO_NET_OFFLINE=true worker-build --profile worker --out-dir build -- --locked
```

La preuve de replay est à jour : **131 migrations / 233 tables / 183 triggers / 22 vues /
224 index**, et 22 scénarios passent. Les preuves D1 utilisent le module Python
`sqlite3` sur `v3/d1/miniflare-D1DatabaseObject/*.sqlite`. Les preuves Storage, Messaging,
Webhooks, Avatars, Vidéos et Realtime utilisent Miniflare v5 avec `modules` et
`modulesRoot`. Ne lancer qu'un seul `worker-build` à la fois. La campagne candidate complète
se lance avec `crates/fullboard/migration/run-local-campaign.sh` ; voir
[`local-campaign.md`](local-campaign.md).

## Commandes opérationnelles

`fullboard-migration` expose `queue-count-*`, `queue-retry`, `maintenance`, `stats-resources`,
`usage-setup`, `vars` et `doctor` contre un état local Wrangler/D1. Voir
[`ops.rs`](../crates/fullboard/migration/src/ops.rs) et le RFC.

## Audits de couverture

- Route-level : [`final-gaps.md`](final-gaps.md) §1 compte **851 déclarations HTTP de
  référence, toutes avec un bras de dispatch et un handler (100 %)**. Les 15 routes manquantes
  d'[`api-mapping.md`](api-mapping.md) et les sections manquantes des audits Console ont été
  implémentées après leurs instantanés.
- Console : 1 011 / 1 011 appels servis (100 %), 0 manquant, 554 surfaces Cloud-only ;
  l'interface n'est pas construite. Détail dans [`console-api-coverage.md`](console-api-coverage.md).
- SDK : 789 méthodes verrouillées — 731 servies, 14 partielles, 0 manquante, 44 preview
  routées. Les décomptes de 758/789 et « 26 méthodes manquantes » proviennent d'instantanés
  antérieurs. Une parité comportementale n'est pas prouvée pour autant.
- Configuration : chaque catalogue `app/config` consommé est couvert par une preuve ; les trois
  écarts suivis (`rows.read`, `documents.read`, extension `.war`) ont été corrigés dans l'arbre.
  Détail dans [`config-coverage.md`](config-coverage.md).
- E2E : 163 manifestes hors `campaign.json`, 149 enregistrés (3 017 scénarios HTTP, 46 realtime), 14 non enregistrés ;
  29 services avec au moins un scénario enregistré. Détail dans [`e2e-coverage.md`](e2e-coverage.md).
- GraphQL : 786 opérations (551 mutations, 235 requêtes) ; 69 sans cible Rust, relevé
  `unresolved` vide. Les 46 champs des notes antérieures ne sont pas reproductibles tels quels.
- Les priorités restantes sont listées dans [`final-gaps.md`](final-gaps.md) §8 (top 20) et dans
  le RFC.