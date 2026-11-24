# Registre final des contrats

Instantané du 24 novembre 2026 à 23:15 UTC, arbre de travail
`work/migration-rust-cloudflare` (HEAD `a53272a8f3`). Le registre est produit par le
binaire construit hors cible ; aucune exécution A/B n'est revendiquée.
`implemented_unverified` signifie qu'un gestionnaire et une preuve locale existent, pas
que la parité avec la référence PHP est mesurée.

## Commande exacte

```sh
CARGO_TARGET_DIR=/tmp/opencode/migration-target \
  cargo +1.99.1 build -p fullboard-migration --offline

/tmp/opencode/migration-target/debug/fullboard-migration contracts \
  > /tmp/opencode/contracts-final.jsonl
```

Le fichier compte **1 510 contrats** :

| État | Nombre | Part |
|---|---:|---:|
| `implemented_unverified` | 504 | 33,4 % |
| `partially_implemented` | 336 | 22,3 % |
| `requires_review` | 570 | 37,7 % |
| `discovered` | 91 | 6,0 % |
| `requires_resolution` | 8 | 0,5 % |
| `blocked` | 1 | 0,1 % |

## Par module

| Module | Total | impl. | part. | review | disc. | res. | bloqué |
|---|---:|---:|---:|---:|---:|---:|---:|
| `apps/console` | 512 | 0 | 0 | 512 | 0 | 0 | 0 |
| `Databases` | 207 | 10 | 174 | 0 | 23 | 0 | 0 |
| `Project` | 188 | 158 | 0 | 0 | 29 | 1 | 0 |
| `Account` | 79 | 66 | 5 | 0 | 8 | 0 | 0 |
| `Messaging` | 52 | 52 | 0 | 0 | 0 | 0 | 0 |
| `bin/*` | 49 | 0 | 0 | 49 | 0 | 0 | 0 |
| `Users` | 47 | 47 | 0 | 0 | 0 | 0 | 0 |
| `Functions` | 34 | 26 | 3 | 0 | 5 | 0 | 0 |
| `Sites` | 27 | 22 | 1 | 0 | 4 | 0 | 0 |
| `VCS` | 26 | 24 | 0 | 0 | 0 | 2 | 0 |
| `Videos` | 25 | 0 | 25 | 0 | 0 | 0 | 0 |
| `Reviews` | 23 | 0 | 23 | 0 | 0 | 0 | 0 |
| `Mock` | 19 | 19 | 0 | 0 | 0 | 0 | 0 |
| `Avatars` | 17 | 0 | 17 | 0 | 0 | 0 | 0 |
| `Migrations` | 17 | 0 | 17 | 0 | 0 | 0 | 0 |
| `Console` | 16 | 0 | 13 | 0 | 1 | 2 | 0 |
| `Organization` | 16 | 0 | 5 | 0 | 11 | 0 | 0 |
| `Health` | 15 | 14 | 0 | 0 | 0 | 0 | 1 |
| `Storage` | 14 | 1 | 13 | 0 | 0 | 0 | 0 |
| `Projects` | 13 | 1 | 3 | 0 | 9 | 0 | 0 |
| `Teams` | 13 | 13 | 0 | 0 | 0 | 0 | 0 |
| `app/controllers` | 13 | 0 | 12 | 0 | 0 | 1 | 0 |
| `Proxy` | 12 | 12 | 0 | 0 | 0 | 0 | 0 |
| `Webhooks` | 12 | 12 | 0 | 0 | 0 | 0 | 0 |
| `Alerts` | 8 | 8 | 0 | 0 | 0 | 0 | 0 |
| `Locale` | 8 | 8 | 0 | 0 | 0 | 0 | 0 |
| `app/config` | 7 | 0 | 0 | 7 | 0 | 0 | 0 |
| `src/Appwrite/Realtime` | 7 | 5 | 1 | 0 | 1 | 0 | 0 |
| `Advisor` | 5 | 0 | 5 | 0 | 0 | 0 | 0 |
| `Presences` | 5 | 0 | 5 | 0 | 0 | 0 | 0 |
| `Tokens` | 5 | 0 | 5 | 0 | 0 | 0 | 0 |
| `GraphQL` | 3 | 0 | 3 | 0 | 0 | 0 | 0 |
| `Notifications` | 3 | 3 | 0 | 0 | 0 | 0 | 0 |
| `app` (autres) | 3 | 1 | 2 | 0 | 0 | 0 | 0 |
| `src/Appwrite/Mqtt` | 3 | 0 | 3 | 0 | 0 | 0 | 0 |
| `S3` | 2 | 0 | 0 | 0 | 0 | 2 | 0 |
| `Usage` | 2 | 2 | 0 | 0 | 0 | 0 | 0 |
| `docker-compose` | 2 | 0 | 0 | 2 | 0 | 0 | 0 |
| `src/Appwrite/Platform` (tâches/workers) | 1 | 0 | 1 | 0 | 0 | 0 | 0 |

## Bascule vers `implemented_unverified`

Les gestionnaires et preuves suivants ont motivé les bascules : `webhooks-proof.mjs`
(26 scénarios), `notifications-usage-proof.mjs` (22), `alerts-proof.mjs` (22),
`vcs-proof.mjs` (30), `mock-routes-proof.mjs` (15), `health-proof.mjs` (18),
`account-flow-proof.mjs` (20), `users-admin-proof.mjs` (gestion serveur, MFA, passkeys),
`teams-lifecycle-proof.mjs` (13), `project-platform-proof.mjs`, `project-oauth2-proof.sql`,
`realtime-edges-proof.mjs`, `compute-execution-proof.mjs` et `runtimes-proof.mjs`. Les
routes `Users` MFA/passkeys, les sondes `Health` et `Project/Delete` ont reçu leur cible de
port pour sortir de `discovered`. Les preuves Storage et Messaging justifient au contraire
le maintien partiel de `Storage` et du contrat worker de dispatch.

## `partially_implemented` restants (336)

| Partiel | Nombre | Limite |
|---|---:|---|
| `Databases` | 174 | marqueurs existants des actions listes/records/schéma, non modifiés ici |
| `Videos` | 25 | aucun transcodeur, redimensionnement/format de miniature en 501, méthodes de requête non portées |
| `Reviews` + `Advisor` | 28 | aucun moteur d'analyse, jetons de dépôt en 501 (`reviews-proof.md`) |
| `Avatars` | 17 | captures d'écran/HEIC en 501, service navigateur absent |
| `Migrations` | 17 | fournisseurs externes en 501 (`migrations-api-proof.mjs`) |
| `Storage` | 13 | `zstd` et antivirus en 501 (`storage-compression`/`storage-encryption`) |
| `Console` | 13 | surfaces Cloud-only hors référence |
| `Account` | 5 | rafraîchissement OAuth2 à adresse personnalisée et lectures de profil restantes |
| `Organization` | 5 | adaptateur directory conservateur (clés/transferts découverts) |
| `Presences` | 5 | limites de présence suivies séparément |
| `Tokens` | 5 | pas de preuve de route dédiée |
| `Functions` | 3 | duplication/builds VCS et template en 501 |
| `Projects` | 3 | directory non prouvé dans son ensemble |
| `GraphQL` | 3 | champs REST manquants |
| `src/Appwrite/Mqtt` | 3 | limites MQTT |
| `Sites` | 1 | duplication/build VCS en 501 |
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

## `discovered` (91)

| Zone | Nombre | Raison |
|---|---:|---|
| `Project` | 29 | 10 profils vidéo, 6 templates e-mail, 5 mock phones, 8 LDAP/SMTP |
| `Databases` | 23 | écritures spatiales/relation, index DocumentsDB/VectorsDB, embeddings sans cible de port |
| `Organization` | 11 | 6 routes de clés, 5 routes de transferts |
| `Projects` | 9 | mock numbers, équipe, 2 suppressions de template, 3 schedules, 2 stages |
| `Account` | 8 | LDAP (stub 501) et 7 routes téléphone sans livraison OTP |
| `Functions` | 5 | 2 templates, déploiements template/VCS, `jobs/event` no-op |
| `Sites` | 4 | 2 templates, déploiements template/VCS |
| `Console` | 1 | template e-mail |
| `src/Appwrite/Realtime` | 1 | `console.tail.<projectId>` non implémenté |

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