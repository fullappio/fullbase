# Registre final des contrats

Instantané du 25 novembre 2026 à 00:08 UTC, arbre de travail
`work/migration-rust-cloudflare` (HEAD `f898f6fc8b`). Le registre est produit par le
binaire construit hors cible ; aucune exécution A/B n'est revendiquée.
`implemented_unverified` signifie qu'un gestionnaire et une preuve locale existent, pas
que la parité avec la référence PHP est mesurée.

## Commande exacte

```sh
CARGO_TARGET_DIR=/tmp/opencode/registry-target \
  cargo +1.99.1 build -p fullboard-migration --offline

/tmp/opencode/registry-target/debug/fullboard-migration contracts \
  > /tmp/opencode/contracts-current.jsonl
```

Le fichier compte **1 510 contrats**. Les règles `port_target` / `port_state` ont été
étendues pour les modules dont le gestionnaire et la preuve locale existent désormais
(voir [Bascule](#bascule-vers-implemented_unverified)).

## États : avant / après

| État | Avant | Après | Delta | Part après |
|---|---:|---:|---:|---:|
| `implemented_unverified` | 504 | 551 | +47 | 36,5 % |
| `partially_implemented` | 336 | 343 | +7 | 22,7 % |
| `requires_review` | 570 | 570 | 0 | 37,7 % |
| `discovered` | 91 | 37 | −54 | 2,5 % |
| `requires_resolution` | 8 | 8 | 0 | 0,5 % |
| `blocked` | 1 | 1 | 0 | 0,1 % |
| **Total** | **1 510** | **1 510** | **0** | **100 %** |

## Delta par module

| Module | `implemented_unverified` | `partially_implemented` | `discovered` | Motif |
|---|---:|---:|---:|---|
| `Project` | +21 | +8 | −29 | profils vidéo, modèles e-mail et numéros factices prouvés ; tests SMTP/LDAP en 501 |
| `Organization` | +11 | 0 | −11 | clés et transferts d'organisation prouvés |
| `Projects` | +9 | 0 | −9 | équipe, numéros factices, suppressions de modèle, schedules et stages prouvés |
| `Tokens` | +5 | −5 | 0 | preuve dédiée des jetons de fichiers |
| `Functions` | 0 | +2 | −2 | déploiements template/VCS suivis, archives distantes non prises en charge |
| `Sites` | 0 | +2 | −2 | déploiements template/VCS suivis, archives distantes non prises en charge |
| `src/Appwrite/Realtime` | +1 | 0 | −1 | canal `console.tail` prouvé |

## Par module (après)

| Module | Total | impl. | part. | review | disc. | res. | bloqué |
|---|---:|---:|---:|---:|---:|---:|---:|
| `apps/console` | 512 | 0 | 0 | 512 | 0 | 0 | 0 |
| `Databases` | 207 | 10 | 174 | 0 | 23 | 0 | 0 |
| `Project` | 188 | 179 | 8 | 0 | 0 | 1 | 0 |
| `Account` | 79 | 66 | 5 | 0 | 8 | 0 | 0 |
| `Messaging` | 52 | 52 | 0 | 0 | 0 | 0 | 0 |
| `bin/*` | 49 | 0 | 0 | 49 | 0 | 0 | 0 |
| `Users` | 47 | 47 | 0 | 0 | 0 | 0 | 0 |
| `Functions` | 34 | 26 | 5 | 0 | 3 | 0 | 0 |
| `Sites` | 27 | 22 | 3 | 0 | 2 | 0 | 0 |
| `VCS` | 26 | 24 | 0 | 0 | 0 | 2 | 0 |
| `Videos` | 25 | 0 | 25 | 0 | 0 | 0 | 0 |
| `Reviews` | 23 | 0 | 23 | 0 | 0 | 0 | 0 |
| `Mock` | 19 | 19 | 0 | 0 | 0 | 0 | 0 |
| `Avatars` | 17 | 0 | 17 | 0 | 0 | 0 | 0 |
| `Migrations` | 17 | 0 | 17 | 0 | 0 | 0 | 0 |
| `Console` | 16 | 0 | 13 | 0 | 1 | 2 | 0 |
| `Organization` | 16 | 11 | 5 | 0 | 0 | 0 | 0 |
| `Health` | 15 | 14 | 0 | 0 | 0 | 0 | 1 |
| `Storage` | 14 | 1 | 13 | 0 | 0 | 0 | 0 |
| `app/controllers` | 13 | 0 | 12 | 0 | 0 | 1 | 0 |
| `Projects` | 13 | 10 | 3 | 0 | 0 | 0 | 0 |
| `Teams` | 13 | 13 | 0 | 0 | 0 | 0 | 0 |
| `Proxy` | 12 | 12 | 0 | 0 | 0 | 0 | 0 |
| `Webhooks` | 12 | 12 | 0 | 0 | 0 | 0 | 0 |
| `Alerts` | 8 | 8 | 0 | 0 | 0 | 0 | 0 |
| `Locale` | 8 | 8 | 0 | 0 | 0 | 0 | 0 |
| `app/config` | 7 | 0 | 0 | 7 | 0 | 0 | 0 |
| `src/Appwrite/Realtime` | 7 | 6 | 1 | 0 | 0 | 0 | 0 |
| `Advisor` | 5 | 0 | 5 | 0 | 0 | 0 | 0 |
| `Presences` | 5 | 0 | 5 | 0 | 0 | 0 | 0 |
| `Tokens` | 5 | 5 | 0 | 0 | 0 | 0 | 0 |
| `app` (autres) | 3 | 1 | 2 | 0 | 0 | 0 | 0 |
| `src/Appwrite/Mqtt` | 3 | 0 | 3 | 0 | 0 | 0 | 0 |
| `GraphQL` | 3 | 0 | 3 | 0 | 0 | 0 | 0 |
| `Notifications` | 3 | 3 | 0 | 0 | 0 | 0 | 0 |
| `docker-compose` | 2 | 0 | 0 | 2 | 0 | 0 | 0 |
| `S3` | 2 | 0 | 0 | 0 | 0 | 2 | 0 |
| `Usage` | 2 | 2 | 0 | 0 | 0 | 0 | 0 |
| `src/Appwrite/Platform` (tâches/workers) | 1 | 0 | 1 | 0 | 0 | 0 | 0 |

## Bascule vers `implemented_unverified`

Les bascules reposent sur des preuves locales et le gestionnaire correspondant :

- `project-platform-proof.mjs` : répertoire et clés d'organisation, transferts de projet,
  changement d'équipe, numéros factices, stages, schedules, modèles e-mail, profils vidéo,
  SMTP et LDAP. Les scénarios `organization-keys.json` (9) et
  `organization-transfers.json` (18) doublent les routes d'organisation dans le manifeste
  de parité ; `catalog-projects.json` couvre le répertoire.
- `compute-execution-proof.mjs` : déploiements `deployments/template` et
  `deployments/vcs` pour les quatre fournisseurs archivés. La cible reste partielle pour
  ces deux contrats car `project/compute/remote.rs` documente encore les archives Entire
  et Origin non prises en charge et les reconstructions Git en 501.
- `storage-tokens-proof.md` / `storage-file-tokens.json` (10 scénarios) : création,
  lecture, liste, mise à jour, révocation et usage des jetons de fichiers. Les routes
  Tokens n'ont plus de 501 et passent de `partially_implemented` à
  `implemented_unverified`.
- Les tests de transport SMTP et LDAP répondent toujours 501
  (`general_service_unsupported`) : `Project` gagne 8 contrats partiels, pas des
  contrats implémentés.
- Les profils vidéo (`Project/Http/Project/Videos/Profiles`) sont prouvés et distincts du
  transcodeur `Videos`, qui reste partiel.
- `realtime-edges-proof.mjs` couvre désormais le canal `console.tail.<projectId>` :
  autorisation admin, forme des métadonnées, familles d'événements et fin du flux lors
  d'un transfert de projet ou d'une perte d'adhésion. Le seul résidu est l'échantillonnage
  par jeton et les frames `console.tail.stats`, absents du Worker.

## `partially_implemented` restants (343)

| Partiel | Nombre | Limite |
|---|---:|---|
| `Databases` | 174 | marqueurs des actions listes/records/schéma, non modifiés ici |
| `Videos` | 25 | aucun transcodeur, redimensionnement/format de miniature en 501, méthodes de requête non portées |
| `Reviews` + `Advisor` | 28 | aucun moteur d'analyse, jetons de dépôt et rapports en 501 |
| `Avatars` | 17 | captures d'écran/HEIC en 501, service navigateur absent |
| `Migrations` | 17 | fournisseurs externes en 501 (`migrations-api-proof.mjs`) |
| `Storage` | 13 | `zstd` et antivirus en 501 (`storage-compression`) |
| `Console` | 13 | surfaces Cloud-only hors référence |
| `Project` | 8 | tests de transport SMTP et LDAP en 501 |
| `Account` | 5 | rafraîchissement OAuth2 à adresse personnalisée et lectures de profil restantes |
| `Organization` | 5 | adaptateur directory conservateur |
| `Presences` | 5 | limites de présence suivies séparément |
| `Functions` | 5 | duplication/reconstruction Git en 501 et archives VCS Entire/Origin non prises en charge |
| `Projects` | 3 | directory non prouvé dans son ensemble |
| `GraphQL` | 3 | champs REST manquants |
| `src/Appwrite/Mqtt` | 3 | limites MQTT |
| `Sites` | 3 | duplication en 501 et archives VCS Entire/Origin non prises en charge |
| `app/controllers` + `app` | 14 | CORS/origine, aperçu, runtimes, `app/mqtt.php` |
| `src/Appwrite/Platform` (worker) | 1 | dispatch Messaging, livraison réseau absente (B16) |
| `src/Appwrite/Realtime` | 1 | message `presence` |

## `requires_review` (570)

| Source | Nombre | Raison |
|---|---:|---|
| `apps/console` | 512 | sources de routes du frontend Console, hors contrats Worker |
| `bin/*` | 49 | commandes de référence sans cible Worker dédiée |
| `app/config` | 7 | catalogues statiques, couverts par `config-coverage-proof.mjs`, pas par route |
| `docker-compose` | 2 | fichiers de déploiement de la référence |

## `discovered` (37)

| Zone | Nombre | Raison |
|---|---:|---|
| `Databases` | 23 | écritures spatiales/relation, index DocumentsDB/VectorsDB, embeddings sans cible de port |
| `Account` | 8 | LDAP (stub 501) et 7 routes téléphone sans livraison OTP |
| `Functions` | 3 | 2 templates, `jobs/event` no-op |
| `Sites` | 2 | 2 templates |
| `Console` | 1 | template e-mail |

## `requires_resolution` (8)

| Contrat | Raison |
|---|---|
| `OPTIONS` de `app/controllers/general.php` | préflight CORS dynamique sans chemin littéral |
| `Console/Http/Alerts/Unsubscribe/Base.php` | chemin construit par la classe de base |
| `Console/Http/Redirects/Base.php` | redirections enregistrées dynamiquement |
| `Project/Http/Project/OAuth2/Base.php` | `PATCH` par fournisseur hérité de `getProviderId()` |
| `S3/Http/S3/Base.php` (2 entrées) | `/v1/s3` et alias `/*` construits depuis une constante |
| `VCS/Http/Authorize/Base.php`, `Callback/Base.php` | classes abstraites fournisseur, chemin fourni par les sous-classes |

## `blocked` (1)

`GET /v1/health/time` : la référence vérifie la dérive d'horloge contre un serveur UDP NTP
externe ; la cible Cloudflare ne permet pas ce réseau sortant.