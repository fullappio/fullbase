<?php

/**
 * Loads the shared A/B seed plan into the frozen Appwrite reference.
 *
 * Runs inside the `appwrite` container, bootstrapped the same way `app/cli.php` is:
 * the platform database factory writes the `projects`, `platforms` and `keys`
 * documents with their `encrypt`/`json` filters, and each new project gets its
 * own namespace and metadata collections exactly like
 * `Organization/Http/Projects/Create.php`.
 *
 * Inputs (environment):
 *   PARITY_SEED_PLAN       plan copied into the container (required)
 *   PARITY_SEED_FIXTURES   directory holding the plan fixtures (required)
 *
 *   PARITY_SEED_BLOBS      directory holding the staged file blobs, each named
 *                          by the SHA-256 of the fixture's `blob` string
 *                          (required only when a storage fixture has files)
 *
 * Supported importers are `projects-sql`, `teams-sql`, `users-sql`,
 * `databases-sql`, `collections-sql`, `records-sql`, `storage-sql`, `compute-sql`,
 * `rules-sql`, `transactions-sql`, `devices-sql`, `messaging-sql`, `alerts-sql`,
 * `migrations-sql`, `videos-sql`, `notifications-sql`, `reviews-sql` and
 * `passkey-challenges-sql`. A plan
 * that names any other importer is rejected before a document is written, so
 * the adapter cannot silently load a subset of the shared plan.
 *
 * Storage buckets, files and file tokens follow Storage/Http/Buckets/Create.php,
 * Storage/Http/Buckets/Files/Create.php and Tokens/Http/Tokens/Buckets/Files/
 * Create.php: the bucket document and its `bucket_<sequence>` collection, the
 * plaintext object on the project's storage device at the reference path, and
 * the file document with the fixture's sequence, dates, permissions,
 * signature, MIME type, sizes and chunk counts. Encrypted, compressed and
 * multi-chunk files and multipart part records are refused.
 *
 * Databases, collections and records are written through the same Utopia
 * database factory the API uses. The metadata documents keep the fixture
 * sequence and dates; the physical schema, relationship junctions and
 * document permissions are produced by `Database::createCollection()`,
 * `Database::createRelationship()` and `Database::createDocuments()` rather
 * than hand-written SQL.
 *
 * Functions, sites, their deployments and variables (`compute-sql`) and proxy
 * rules with their certificate and DNS checks (`rules-sql`) are metadata only:
 * no build runs and no artifact is written to the reference device, so a
 * scenario that executes a function, serves a site or downloads a deployment
 * archive still needs a real build on the reference.
 */

declare(strict_types=1);

require_once '/usr/src/code/app/init.php';

use Appwrite\Database\Provisioner;
use Appwrite\Platform\Modules\Databases\Pool;
use Swoole\Runtime;
use Utopia\Audit\Adapter\Database as AdapterDatabase;
use Utopia\Audit\Audit;
use Utopia\Auth\Proofs\Token;
use Utopia\Compression\Compression;
use Utopia\Config\Config;
use Utopia\Database\Attribute as DatabaseAttribute;
use Utopia\Database\Collection;
use Utopia\Database\Collection\Update as CollectionUpdate;
use Utopia\Database\Database;
use Utopia\Database\DateTime;
use Utopia\Database\Document;
use Utopia\Database\Exception\Duplicate as DuplicateException;
use Utopia\Database\Id;
use Utopia\Database\Index as DatabaseIndex;
use Utopia\Database\Permission as DbPermission;
use Utopia\Database\Query;
use Utopia\Database\Relationship;
use Utopia\Database\RelationshipDeleteAction;
use Utopia\Database\RelationshipType;
use Utopia\Database\Role;
use Utopia\Database\Storage;
use Utopia\Database\Validator\Authorization;
use Utopia\Psr7\Stream;
use Utopia\Query\Builder\Statement;
use Utopia\Query\OrderDirection;
use Utopia\Query\Schema\PostgreSQL as PostgresSchema;

use function Swoole\Coroutine\run;

Runtime::enableCoroutine(SWOOLE_HOOK_ALL);

final class SeedFailure extends RuntimeException
{
}

/**
 * @return array{record: array<string, mixed>, number: int}
 */
function decode_record(string $line, int $number, string $fixture): array
{
    try {
        $record = \json_decode($line, true, 512, JSON_THROW_ON_ERROR);
    } catch (JsonException $error) {
        throw new SeedFailure("{$fixture} record {$number}: invalid JSON: {$error->getMessage()}");
    }

    if (!\is_array($record) || \array_is_list($record)) {
        throw new SeedFailure("{$fixture} record {$number}: expected a JSON object");
    }

    $id = $record['$id']
        ?? $record['team']['$id']
        ?? $record['user']['$id']
        ?? $record['database']['$id']
        ?? $record['collection']['$id']
        ?? $record['document']['$id']
        ?? $record['row']['$id']
        ?? $record['bucket']['$id']
        ?? $record['file']['$id']
        ?? $record['token']['$id']
        ?? $record['resource']['$id']
        ?? $record['rule']['$id']
        ?? $record['transaction']['$id']
        ?? $record['device']['$id']
        ?? $record['provider']['$id']
        ?? $record['topic']['$id']
        ?? $record['subscriber']['$id']
        ?? $record['message']['$id']
        ?? $record['pushLedger']['$id']
        ?? $record['monitor']['$id']
        ?? $record['alert']['$id']
        ?? $record['migration']['$id']
        ?? $record['video']['$id']
        ?? $record['notification']['$id']
        ?? $record['installation']['$id']
        ?? $record['repository']['$id']
        ?? $record['review']['$id']
        ?? $record['learning']['$id']
        ?? $record['report']['$id']
        ?? $record['presence']['$id']
        ?? $record['challenge']['$id']
        ?? $record['log']['$id']
        // Usage rows (usage-seed.jsonl) are identified by their sequence.
        ?? (\is_scalar($record['event']['sequence'] ?? null) ? 'usage-' . $record['event']['sequence'] : null)
        ?? (\is_scalar($record['gauge']['sequence'] ?? null) ? 'usage-' . $record['gauge']['sequence'] : null)
        ?? null;
    if (($record['kind'] ?? null) === 'part') {
        throw new SeedFailure("{$fixture} record {$number}: multipart part records are not representable; the reference local device stores the joined file");
    }
    if (!\is_string($id) || $id === '') {
        throw new SeedFailure("{$fixture} record {$number}: missing \$id");
    }

    return ['record' => $record, 'number' => $number, 'fixture' => $fixture];
}

/**
 * @param array<string, mixed> $fixture
 * @return array<string, mixed>
 */
function default_auths(): array
{
    return [
        'limit' => 0,
        'maxSessions' => APP_LIMIT_USER_SESSIONS_DEFAULT,
        'passwordHistory' => 0,
        'passwordDictionary' => false,
        'passwordRotation' => [
            'enabled' => false,
            'maxAge' => 31536000,
        ],
        'duration' => TOKEN_EXPIRATION_LOGIN_LONG,
        'personalDataCheck' => false,
        'passwordPwned' => [
            'enabled' => true,
            'sessions' => false,
            'users' => false,
        ],
        'disposableEmails' => false,
        'canonicalEmails' => false,
        'freeEmails' => false,
        'corporateEmails' => false,
        'mockNumbers' => [],
        'sessionAlerts' => false,
        'membershipsUserName' => false,
        'membershipsUserEmail' => false,
        'membershipsMfa' => false,
        'membershipsUserId' => false,
        'membershipsUserPhone' => false,
        'invalidateSessions' => true,
        'mfaFactors' => [
            'totp' => true,
            'email' => true,
            'phone' => true,
            'custom' => false,
        ],
    ];
}

/**
 * @param array<string, mixed> $record
 * @return array<string, mixed>
 */
function project_auths(array $record): array
{
    // Store exactly the fixture's auth settings. The reference fills defaults at
    // read time for behaviour, but its project response exposes the stored map
    // (for example V26's authSessionsLimit reads maxSessions with a 0 default);
    // injecting server defaults here would make the reference disagree with the
    // same export on the candidate.
    $fixture = $record['auths'] ?? [];
    if (!\is_array($fixture)) {
        throw new SeedFailure("{$record['$id']}: auths must be an object");
    }
    $auths = [];
    foreach ($fixture as $key => $value) {
        if (\is_string($key)) {
            $auths[$key] = $value;
        }
    }

    return $auths;
}

/**
 * @param array<string, mixed> $record
 */
function record_object(array $record, string $field): array
{
    $value = $record[$field] ?? [];
    if (!\is_array($value)) {
        throw new SeedFailure("{$record['$id']}: {$field} must be an object or array");
    }

    return $value;
}

function json_list(mixed $value, string $field, string $project): array
{
    if ($value === null) {
        return [];
    }
    if (!\is_array($value) || !\array_is_list($value)) {
        throw new SeedFailure("{$project}: {$field} must be an array");
    }

    return $value;
}

/**
 * @param array<string, mixed> $record
 * @return array<string, string>
 */
function project_permissions(array $record, Document $team): array
{
    if (isset($record['$permissions']) && \is_array($record['$permissions'])) {
        return \array_values(\array_filter($record['$permissions'], 'is_string'));
    }

    $teamId = Id::custom($team->getId());
    $permissions = [];
    foreach (['owner', 'developer'] as $role) {
        $permissions[] = DbPermission::read(Role::team($teamId, $role));
        $permissions[] = DbPermission::update(Role::team($teamId, $role));
        $permissions[] = DbPermission::delete(Role::team($teamId, $role));
    }

    return $permissions;
}

function create_team(Database $db, Authorization $authorization, string $teamId): Document
{
    $team = $authorization->skip(fn () => $db->getDocument('teams', $teamId));
    if (!$team->isEmpty()) {
        return $team;
    }

    return $authorization->skip(fn () => $db->createDocument('teams', new Document([
        '$id' => $teamId,
        'name' => $teamId,
        'total' => 0,
        'search' => $teamId,
        'prefs' => new \stdClass(),
        'labels' => [],
    ])));
}

/**
 * @return list<string>
 */
function team_permissions(string $teamId): array
{
    return [
        DbPermission::read(Role::team(Id::custom($teamId))),
        DbPermission::update(Role::team(Id::custom($teamId), 'owner')),
        DbPermission::delete(Role::team(Id::custom($teamId), 'owner')),
    ];
}

function purge(Database $db, Authorization $authorization, string $collection, string $id): void
{
    $authorization->skip(fn () => $db->purgeCachedDocument($collection, $id));
}

/**
 * Writable attribute keys of a collection, excluding virtual subquery fields.
 *
 * @return list<string>
 */
function writable_keys(string $group, string $collection): array
{
    static $cache = [];
    $name = $group . '.' . $collection;
    if (isset($cache[$name])) {
        return $cache[$name];
    }

    $collections = Config::getParam('collections', []);
    $definition = $collections[$group][$collection] ?? null;
    if (!\is_array($definition)) {
        throw new SeedFailure("collection definition missing: {$name}");
    }

    $keys = [];
    foreach ($definition['attributes'] as $attribute) {
        $key = $attribute->key;
        if ($key === '') {
            continue;
        }
        $virtual = false;
        foreach ($attribute->filters as $filter) {
            if (\is_string($filter) && \str_starts_with($filter, 'subQuery')) {
                $virtual = true;
                break;
            }
        }
        if (!$virtual) {
            $keys[] = $key;
        }
    }
    $cache[$name] = $keys;

    return $keys;
}

/**
 * Open the AES-128-GCM envelope written by Appwrite's `encrypt` filter.
 * Historical fixtures carry the envelope as an object or a JSON string; a
 * plain value passes through unchanged.
 */
function open_legacy(mixed $value): mixed
{
    $envelope = null;
    if (\is_array($value) && isset($value['data'], $value['method'], $value['iv'], $value['tag'])) {
        $envelope = $value;
    } elseif (\is_string($value) && \str_starts_with(\ltrim($value), '{')) {
        $decoded = \json_decode($value, true);
        if (\is_array($decoded) && isset($decoded['data'], $decoded['method'], $decoded['iv'], $decoded['tag'])) {
            $envelope = $decoded;
        }
    }
    if ($envelope === null) {
        return $value;
    }

    $version = (string) ($envelope['version'] ?? '1');
    $key = \getenv('_APP_OPENSSL_KEY_V' . $version);
    if (!\is_string($key) || $key === '') {
        throw new SeedFailure("missing encryption key version {$version} for a historical secret");
    }
    if ($key === 'your-secret-key') {
        throw new SeedFailure('the instance still uses the placeholder encryption key');
    }

    $raw = \base64_decode((string) $envelope['data'], true);
    if ($raw === false) {
        $raw = \hex2bin((string) $envelope['data']);
    }
    if ($raw === false) {
        throw new SeedFailure('historical secret data is not base64 or hex');
    }
    $iv = \hex2bin((string) $envelope['iv']);
    $tag = \hex2bin((string) $envelope['tag']);
    if ($iv === false || $tag === false) {
        throw new SeedFailure('historical secret IV or tag is not hex');
    }

    $plain = \openssl_decrypt(
        $raw,
        (string) $envelope['method'],
        \str_pad(\substr($key, 0, 16), 16, "\0"),
        OPENSSL_RAW_DATA,
        $iv,
        $tag,
    );
    if ($plain === false) {
        throw new SeedFailure('historical secret could not be decrypted with the configured key');
    }

    return $plain;
}

/**
 * @param array<string, mixed> $value
 * @return array<string, mixed>
 */
function decode_secrets(array $value): array
{
    foreach ($value as $key => $item) {
        if (\is_array($item)) {
            $value[$key] = decode_secrets($item);
        } elseif (\is_string($key) && \preg_match('/(secret|token|password|code)/i', $key) === 1) {
            $value[$key] = open_legacy($item);
        }
    }

    return $value;
}

/**
 * @param array<string, mixed> $record
 */
function document_fields(Database $db, string $group, string $collection, array $record, array $extra = []): Document
{
    $fields = [];
    $keys = writable_keys($group, $collection);
    foreach ($keys as $key) {
        if (\array_key_exists($key, $record)) {
            $fields[$key] = $record[$key];
        }
    }
    foreach ($extra as $key => $value) {
        $fields[$key] = $value;
    }
    if (\array_key_exists('$id', $record)) {
        $fields['$id'] = $record['$id'];
    }
    if (\array_key_exists('$sequence', $record)) {
        $fields['$sequence'] = $record['$sequence'];
    }
    if (\array_key_exists('$permissions', $record)) {
        $fields['$permissions'] = $record['$permissions'];
    }
    if (\array_key_exists('$createdAt', $record)) {
        $fields['$createdAt'] = $record['$createdAt'];
    }
    if (\array_key_exists('$updatedAt', $record)) {
        $fields['$updatedAt'] = $record['$updatedAt'];
    }

    foreach (['password', 'secret', 'mfaRecoveryCodes', 'providerAccessToken', 'providerRefreshToken', 'providerIdToken', 'secrets'] as $key) {
        if (\array_key_exists($key, $fields)) {
            $fields[$key] = \is_array($fields[$key]) && \array_is_list($fields[$key])
                ? \array_map(open_legacy(...), $fields[$key])
                : open_legacy($fields[$key]);
        }
    }

    return new Document($fields);
}

/**
 * Create the namespace and the metadata collections a project owns, matching
 * the provisioning branch of Organization/Http/Projects/Create.php.
 */
function provision_project(Provisioner $databaseFactory, Document $project): void
{
    $dbForProject = $databaseFactory->provisioning($project);
    $dbForProject->create();

    $audit = new Audit(new AdapterDatabase($dbForProject));
    $audit->setup();

    $collections = Config::getParam('collections', [])['projects'] ?? [];
    foreach ($collections as $key => $collection) {
        if (($collection['$collection'] ?? '') !== Database::METADATA) {
            continue;
        }
        try {
            $dbForProject->createCollection(Collection::create(
                id: (string) $key,
                attributes: $collection['attributes'],
                indexes: $collection['indexes'],
            ));
        } catch (\Utopia\Database\Exception\Duplicate) {
            // Already provisioned by an earlier, interrupted run.
        }
    }
}

/**
 * Remove the project's existing keys and platforms before recreating them, so
 * a re-run converges instead of growing duplicates.
 */
function reset_children(Database $db, Authorization $authorization, string $projectId): void
{
    $documents = $authorization->skip(fn () => $db->find('keys', [
        Query::equal('resourceType', ['projects']),
        Query::equal('resourceId', [$projectId]),
        Query::limit(1000),
    ]));
    foreach ($documents as $document) {
        $authorization->skip(fn () => $db->deleteDocument('keys', $document->getId()));
    }

    $documents = $authorization->skip(fn () => $db->find('platforms', [
        Query::equal('projectId', [$projectId]),
        Query::limit(1000),
    ]));
    foreach ($documents as $document) {
        $authorization->skip(fn () => $db->deleteDocument('platforms', $document->getId()));
    }
}

/**
 * @param array<string, mixed> $record
 */
function seed_project(
    Database $dbForPlatform,
    Provisioner $databaseFactory,
    Authorization $authorization,
    array $record,
    string $dsn,
    array &$teams,
): void {
    $id = $record['$id'];
    $name = \is_string($record['name'] ?? null) ? $record['name'] : $id;
    $teamId = \is_string($record['teamId'] ?? null) && $record['teamId'] !== ''
        ? $record['teamId']
        : 'parity-seed';
    if (!isset($teams[$teamId])) {
        $teams[$teamId] = create_team($dbForPlatform, $authorization, $teamId);
    }
    $team = $teams[$teamId];

    $services = record_object($record, 'services');
    if ($services === []) {
        $services = new \stdClass();
    }
    $apis = record_object($record, 'apis');
    $labels = json_list($record['labels'] ?? null, 'labels', $id);
    $prefs = $record['prefs'] ?? new \stdClass();
    if (\is_array($prefs) && $prefs === []) {
        $prefs = new \stdClass();
    }
    $platforms = \is_array($record['platforms'] ?? null) ? $record['platforms'] : [];
    $keys = \is_array($record['keys'] ?? null) ? $record['keys'] : [];
    $accessedAt = \is_string($record['accessedAt'] ?? null) ? $record['accessedAt'] : DateTime::now();

    $existing = $authorization->skip(fn () => $dbForPlatform->getDocument('projects', $id));
    $fields = [
        'name' => $name,
        'teamInternalId' => (string) $team->getSequence(),
        'teamId' => \is_string($record['teamId'] ?? null) ? $record['teamId'] : '',
        'region' => \is_string($record['region'] ?? null) && $record['region'] !== '' ? $record['region'] : 'default',
        'version' => APP_VERSION_STABLE,
        'services' => $services,
        'apis' => $apis,
        'platforms' => null,
        'oAuthProviders' => $record['oAuthProviders'] ?? [],
        'webhooks' => null,
        'keys' => null,
        'auths' => project_auths($record),
        'accessedAt' => $accessedAt,
        'search' => \implode(' ', [$id, $name]),
        'database' => $dsn,
        'labels' => $labels,
        'status' => \is_string($record['status'] ?? null) && $record['status'] !== ''
            ? $record['status']
            : PROJECT_STATUS_ACTIVE,
        'description' => \is_string($record['description'] ?? null) ? $record['description'] : '',
        'prefs' => $prefs,
        '$permissions' => project_permissions($record, $team),
    ];
    if (\is_string($record['$createdAt'] ?? null)) {
        $fields['$createdAt'] = $record['$createdAt'];
    }
    if (\is_string($record['$updatedAt'] ?? null)) {
        $fields['$updatedAt'] = $record['$updatedAt'];
    }
    foreach (['pingCount', 'pingedAt', 'onboarding', 'blocks', 'wafEnabled', 'logo', 'url', 'legalName', 'legalCountry', 'legalState', 'legalCity', 'legalAddress', 'legalTaxId'] as $field) {
        if (\array_key_exists($field, $record)) {
            $fields[$field] = $record[$field];
        }
    }

    if ($existing->isEmpty()) {
        $document = new Document(['$id' => $id] + $fields);
        $project = $authorization->skip(fn () => $dbForPlatform->createDocument('projects', $document));
        provision_project($databaseFactory, $project);
    } else {
        $project = $authorization->skip(fn () => $dbForPlatform->updateDocument(
            'projects',
            $id,
            new Document($fields),
        ));
    }
    purge($dbForPlatform, $authorization, 'projects', $id);

    reset_children($dbForPlatform, $authorization, $id);

    foreach ($platforms as $index => $platform) {
        if (!\is_array($platform)) {
            throw new SeedFailure("{$id}: platform {$index} must be an object");
        }
        $hostname = \is_string($platform['hostname'] ?? null) ? $platform['hostname'] : '';
        $platformId = \is_string($platform['$id'] ?? null) && $platform['$id'] !== ''
            ? $platform['$id']
            : Id::unique();
        $document = new Document([
            '$id' => $platformId,
            '$permissions' => [],
            'projectInternalId' => (string) $project->getSequence(),
            'projectId' => $id,
            'type' => \is_string($platform['type'] ?? null) ? $platform['type'] : 'web',
            'name' => \is_string($platform['name'] ?? null) && $platform['name'] !== ''
                ? $platform['name']
                : ($hostname !== '' ? $hostname : $platformId),
            'key' => \is_string($platform['key'] ?? null) ? $platform['key'] : '',
            'hostname' => $hostname,
            'store' => \is_string($platform['store'] ?? null) ? $platform['store'] : '',
            'fingerprints' => \is_array($platform['fingerprints'] ?? null)
                ? \array_values(\array_filter($platform['fingerprints'], 'is_string'))
                : [],
        ]);
        if (\is_string($platform['$createdAt'] ?? null)) {
            $document->setAttribute('$createdAt', $platform['$createdAt']);
        }
        if (\is_string($platform['$updatedAt'] ?? null)) {
            $document->setAttribute('$updatedAt', $platform['$updatedAt']);
        }
        $authorization->skip(fn () => $dbForPlatform->createDocument('platforms', $document));
    }

    foreach ($keys as $index => $key) {
        if (!\is_array($key)) {
            throw new SeedFailure("{$id}: key {$index} must be an object");
        }
        $secret = $key['secret'] ?? null;
        if (!\is_string($secret) || $secret === '') {
            throw new SeedFailure("{$id}: key {$index} has no secret");
        }
        $scopes = json_list($key['scopes'] ?? null, 'scopes', $id);
        if ($scopes === []) {
            throw new SeedFailure("{$id}: key {$index} has no scopes");
        }
        $keyId = \is_string($key['$id'] ?? null) && $key['$id'] !== '' ? $key['$id'] : Id::unique();
        $expire = \is_string($key['expire'] ?? null) && $key['expire'] !== '' ? $key['expire'] : null;
        $document = new Document([
            '$id' => $keyId,
            '$permissions' => [],
            'resourceType' => 'projects',
            'resourceId' => $id,
            'resourceInternalId' => (string) $project->getSequence(),
            'name' => \is_string($key['name'] ?? null) && $key['name'] !== '' ? $key['name'] : $keyId,
            'description' => \is_string($key['description'] ?? null) ? $key['description'] : '',
            'scopes' => \array_values(\array_filter($scopes, 'is_string')),
            'secret' => $secret,
            'expire' => $expire,
            'accessedAt' => \is_string($key['accessedAt'] ?? null) && $key['accessedAt'] !== ''
                ? $key['accessedAt']
                : null,
            'sdks' => \is_array($key['sdks'] ?? null)
                ? \array_values(\array_filter($key['sdks'], 'is_string'))
                : [],
        ]);
        if (\is_string($key['$createdAt'] ?? null)) {
            $document->setAttribute('$createdAt', $key['$createdAt']);
        }
        if (\is_string($key['$updatedAt'] ?? null)) {
            $document->setAttribute('$updatedAt', $key['$updatedAt']);
        }
        $authorization->skip(fn () => $dbForPlatform->createDocument('keys', $document));
    }

    $variables = seed_project_variables($databaseFactory, $authorization, $project, $record);
    if ($variables > 0) {
        echo "project {$id}: {$variables} project variable(s)\n";
    }

    purge($dbForPlatform, $authorization, 'projects', $id);
}

/**
 * The database that owns a fixture's resources. `console` lives on the
 * platform database; every other project owns a namespace created by the
 * project seeder.
 *
 * @param array<string, Database> $cache
 * @return array{0: Database, 1: string}
 */
function database_for_project(
    Database $dbForPlatform,
    Provisioner $databaseFactory,
    Authorization $authorization,
    array &$cache,
    string $projectId,
): array {
    if ($projectId === 'console') {
        return [$dbForPlatform, 'console'];
    }
    if (isset($cache[$projectId])) {
        return [$cache[$projectId], 'projects'];
    }

    $project = $authorization->skip(fn () => $dbForPlatform->getDocument('projects', $projectId));
    if ($project->isEmpty()) {
        throw new SeedFailure("project {$projectId} is not loaded; put its project fixture earlier in the plan");
    }
    $database = $databaseFactory->project($project);
    $database->setPreserveDates(true);
    $cache[$projectId] = $database;

    return [$database, 'projects'];
}

/**
 * @param array<string, mixed> $record
 */
function seed_team(
    Database $dbForPlatform,
    Provisioner $databaseFactory,
    Authorization $authorization,
    array &$databases,
    array $record,
): void {
    $projectId = $record['projectId'] ?? null;
    if (!\is_string($projectId) || $projectId === '') {
        throw new SeedFailure('team record has no projectId');
    }
    $team = $record['team'] ?? null;
    if (!\is_array($team) || !\is_string($team['$id'] ?? null) || $team['$id'] === '') {
        throw new SeedFailure("{$projectId}: team record has no team \$id");
    }

    [$db, $group] = database_for_project($dbForPlatform, $databaseFactory, $authorization, $databases, $projectId);
    $id = $team['$id'];
    $fields = \array_merge($team, [
        // Teams/Http/Teams/Create.php gives every team these permissions; a
        // member session cannot read a team stored without them.
        '$permissions' => \is_array($team['$permissions'] ?? null) ? $team['$permissions'] : team_permissions($id),
        'name' => \is_string($team['name'] ?? null) && $team['name'] !== '' ? $team['name'] : $id,
        'search' => \is_string($team['name'] ?? null) && $team['name'] !== '' ? $team['name'] : $id,
        'total' => \is_int($team['total'] ?? null) ? $team['total'] : 0,
        'prefs' => \is_array($team['prefs'] ?? null) && $team['prefs'] !== [] ? $team['prefs'] : new \stdClass(),
        'labels' => \is_array($team['labels'] ?? null) ? \array_values($team['labels']) : [],
    ]);
    $document = document_fields($db, $group, 'teams', $fields);

    $existing = $authorization->skip(fn () => $db->getDocument('teams', $id));
    if ($existing->isEmpty()) {
        $authorization->skip(fn () => $db->createDocument('teams', $document));
    } else {
        $authorization->skip(fn () => $db->updateDocument('teams', $id, $document));
    }
    purge($db, $authorization, 'teams', $id);
    echo "team {$projectId}/{$id}: loaded\n";
}

/**
 * @param array<string, Database> $databases
 * @return array{0: Database, 1: string, 2: Document}
 */
function load_project_database(
    Database $dbForPlatform,
    Provisioner $databaseFactory,
    Authorization $authorization,
    array &$databases,
    string $projectId,
): array {
    [$db, $group] = database_for_project($dbForPlatform, $databaseFactory, $authorization, $databases, $projectId);
    if ($projectId === 'console') {
        return [$db, $group, new Document()];
    }
    $project = $authorization->skip(fn () => $dbForPlatform->getDocument('projects', $projectId));

    return [$db, $group, $project];
}

/**
 * @param array<string, Database> $databases
 * @param array<string, Document> $teams
 */
function ensure_project_team(
    Database $db,
    Authorization $authorization,
    string $group,
    string $projectId,
    string $teamId,
    array &$teams,
): Document {
    $cacheKey = $projectId . '/' . $teamId;
    if (isset($teams[$cacheKey])) {
        return $teams[$cacheKey];
    }
    $team = $authorization->skip(fn () => $db->getDocument('teams', $teamId));
    if ($team->isEmpty()) {
        $team = $authorization->skip(fn () => $db->createDocument('teams', document_fields($db, $group, 'teams', [
            '$id' => $teamId,
            '$permissions' => team_permissions($teamId),
            'name' => $teamId,
            'search' => $teamId,
            'total' => 0,
            'prefs' => new \stdClass(),
            'labels' => [],
        ])));
    }
    $teams[$cacheKey] = $team;

    return $team;
}

/**
 * @param array<string, mixed> $record
 * @param array<string, Database> $databases
 * @param array<string, Document> $teams
 */
/**
 * The permissions the reference writes on a user's child document when the
 * API creates it: read/update/delete for the owner (Account Sessions, Tokens,
 * Recovery, Identities, Targets, MFA and Passkeys create actions) and, for a
 * membership, read("any") plus the team owner's update/delete
 * (Teams/Http/Memberships/Create.php). Account routes update and delete these
 * documents without skipping authorization, so a child seeded without them
 * fails with `user_unauthorized`. A fixture's own `$permissions` wins.
 *
 * @param array<string, mixed> $child
 * @return array<string, mixed>
 */
function with_owner_permissions(array $child, string $userId, ?string $teamId = null): array
{
    if (\array_key_exists('$permissions', $child) && \is_array($child['$permissions'])) {
        return $child;
    }
    $user = Role::user(Id::custom($userId));
    $child['$permissions'] = $teamId === null
        ? [
            DbPermission::read($user),
            DbPermission::update($user),
            DbPermission::delete($user),
        ]
        : [
            DbPermission::read(Role::any()),
            DbPermission::update($user),
            DbPermission::update(Role::team(Id::custom($teamId), 'owner')),
            DbPermission::delete($user),
            DbPermission::delete(Role::team(Id::custom($teamId), 'owner')),
        ];

    return $child;
}

/**
 * The permissions the reference gives a linked identity (Account/Base.php, the
 * identity link): readable by anyone, so the provider-email reservation reads in
 * Account/Create, Email/Update and Teams/Memberships/Create see another user's
 * identity, writable and deletable by its owner.
 */
function with_identity_permissions(array $child, string $userId): array
{
    if (\array_key_exists('$permissions', $child) && \is_array($child['$permissions'])) {
        return $child;
    }
    $user = Role::user(Id::custom($userId));
    $child['$permissions'] = [
        DbPermission::read(Role::any()),
        DbPermission::update($user),
        DbPermission::delete($user),
    ];

    return $child;
}

function seed_user(
    Database $dbForPlatform,
    Provisioner $databaseFactory,
    Authorization $authorization,
    array &$databases,
    array &$teams,
    array $record,
): void {
    $projectId = $record['projectId'] ?? null;
    if (!\is_string($projectId) || $projectId === '') {
        throw new SeedFailure('user record has no projectId');
    }
    $user = $record['user'] ?? null;
    if (!\is_array($user) || !\is_string($user['$id'] ?? null) || $user['$id'] === '') {
        throw new SeedFailure("{$projectId}: user record has no user \$id");
    }

    [$db, $group] = load_project_database(
        $dbForPlatform,
        $databaseFactory,
        $authorization,
        $databases,
        $projectId,
    );

    $id = $user['$id'];
    $email = \is_string($user['email'] ?? null) && $user['email'] !== '' ? $user['email'] : null;
    $phone = \is_string($user['phone'] ?? null) && $user['phone'] !== '' ? $user['phone'] : null;
    $name = \is_string($user['name'] ?? null) ? $user['name'] : '';
    $labels = \is_array($user['labels'] ?? null) ? \array_values($user['labels']) : [];
    $search = \implode(' ', \array_filter([$id, $email ?? '', $name, $phone ?? '']));
    if ($labels !== []) {
        $search .= ' ' . \implode(' ', \array_map(fn (string $label) => 'label:' . $label, $labels));
    }
    $fields = [
        '$id' => $id,
        '$permissions' => [
            DbPermission::read(Role::any()),
            DbPermission::update(Role::user(Id::custom($id))),
            DbPermission::delete(Role::user(Id::custom($id))),
        ],
        '$createdAt' => \is_string($user['$createdAt'] ?? null) ? $user['$createdAt'] : null,
        '$updatedAt' => \is_string($user['$updatedAt'] ?? null) ? $user['$updatedAt'] : null,
        'search' => $search,
        'registration' => \is_string($user['registration'] ?? null) && $user['registration'] !== ''
            ? $user['registration']
            : DateTime::now(),
        'accessedAt' => \is_string($user['accessedAt'] ?? null) && $user['accessedAt'] !== ''
            ? $user['accessedAt']
            : DateTime::now(),
        'status' => \is_bool($user['status'] ?? null) ? $user['status'] : true,
        'email' => $email,
        'phone' => $phone,
        'name' => $name,
        'emailVerification' => \is_bool($user['emailVerification'] ?? null) ? $user['emailVerification'] : false,
        'phoneVerification' => \is_bool($user['phoneVerification'] ?? null) ? $user['phoneVerification'] : false,
        'reset' => \is_bool($user['reset'] ?? null) ? $user['reset'] : false,
        'mfa' => \is_bool($user['mfa'] ?? null) ? $user['mfa'] : false,
        'impersonator' => \is_bool($user['impersonator'] ?? null) ? $user['impersonator'] : false,
        'prefs' => \is_array($user['prefs'] ?? null) && $user['prefs'] !== [] ? $user['prefs'] : new \stdClass(),
        'labels' => $labels,
        'passwordHistory' => \is_array($user['passwordHistory'] ?? null)
            ? \array_map(open_legacy(...), $user['passwordHistory'])
            : [],
        'mfaRecoveryCodes' => \is_array($user['mfaRecoveryCodes'] ?? null)
            ? \array_map(open_legacy(...), $user['mfaRecoveryCodes'])
            : [],
        'password' => \is_string($user['password'] ?? null) ? open_legacy($user['password']) : '',
        'hash' => \is_string($user['hash'] ?? null) && $user['hash'] !== '' ? $user['hash'] : 'argon2',
        'hashOptions' => \is_array($user['hashOptions'] ?? null) && $user['hashOptions'] !== []
            ? $user['hashOptions']
            : new \stdClass(),
        // An empty passwordUpdate marks an account that never set a password
        // (Email/Update.php, Phone/Update.php); the candidate importer keeps it empty.
        'passwordUpdate' => \is_string($user['passwordUpdate'] ?? null) && $user['passwordUpdate'] !== ''
            ? $user['passwordUpdate']
            : null,
    ];
    if (\array_key_exists('photoId', $user)) {
        $fields['photoId'] = $user['photoId'];
    }
    if (\array_key_exists('photoSize', $user)) {
        $fields['photoSize'] = $user['photoSize'];
    }
    if (\array_key_exists('alertsUnsubscribed', $user)) {
        $fields['alertsUnsubscribed'] = $user['alertsUnsubscribed'];
    }
    $document = document_fields($db, $group, 'users', $fields);

    $existing = $authorization->skip(fn () => $db->getDocument('users', $id));
    if ($existing->isEmpty()) {
        $created = $authorization->skip(fn () => $db->createDocument('users', $document));
    } else {
        $created = $authorization->skip(fn () => $db->updateDocument('users', $id, $document));
    }
    $sequence = (string) $created->getSequence();
    $internal = ['userInternalId' => $sequence, 'userId' => $id];

    foreach (['sessions', 'tokens', 'identities', 'targets', 'authenticators', 'challenges', 'memberships'] as $collection) {
        $authorization->skip(fn () => $db->deleteDocuments($collection, [
            Query::equal('userInternalId', [$sequence]),
        ]));
    }

    foreach (\is_array($user['memberships'] ?? null) ? $user['memberships'] : [] as $membership) {
        if (!\is_array($membership) || !\is_string($membership['$id'] ?? null) || !\is_string($membership['teamId'] ?? null)) {
            throw new SeedFailure("{$projectId}/{$id}: invalid membership");
        }
        $team = ensure_project_team($db, $authorization, $group, $projectId, $membership['teamId'], $teams);
        $child = \array_merge($internal, [
            '$id' => $membership['$id'],
            'teamInternalId' => (string) $team->getSequence(),
            'teamId' => $team->getId(),
            'roles' => \is_array($membership['roles'] ?? null) ? \array_values($membership['roles']) : [],
            'invited' => \is_string($membership['invited'] ?? null) ? $membership['invited'] : DateTime::now(),
            'joined' => \is_string($membership['joined'] ?? null) ? $membership['joined'] : null,
            'confirm' => \is_bool($membership['confirm'] ?? null) ? $membership['confirm'] : false,
        ]);
        // Keep the fixture dates, which the candidate importer stores as well.
        foreach (['$createdAt', '$updatedAt'] as $date) {
            if (\is_string($membership[$date] ?? null) && $membership[$date] !== '') {
                $child[$date] = $membership[$date];
            }
        }
        if (\array_key_exists('secret', $membership)) {
            $child['secret'] = open_legacy($membership['secret']);
        }
        if (\array_key_exists('$permissions', $membership)) {
            $child['$permissions'] = $membership['$permissions'];
        }
        $child = with_owner_permissions($child, $id, $team->getId());
        $authorization->skip(fn () => $db->createDocument('memberships', document_fields($db, $group, 'memberships', $child)));
    }

    $sessionSequences = [];
    foreach (\is_array($user['sessions'] ?? null) ? $user['sessions'] : [] as $session) {
        if (!\is_array($session) || !\is_string($session['$id'] ?? null)) {
            throw new SeedFailure("{$projectId}/{$id}: invalid session");
        }
        $child = \array_merge($internal, $session, [
            '$id' => $session['$id'],
            'secret' => open_legacy($session['secret'] ?? ''),
        ]);
        $child = with_owner_permissions($child, $id);
        // A session's sequence is internal (the Session model never returns it)
        // and links to devices are resolved after load. Writing the fixture's
        // value would not advance the table's identity sequence, so the next
        // session the API creates in this project would collide with it
        // (Unique index violation, HTTP 500). Let the database assign it.
        unset($child['$sequence']);
        $stored = $authorization->skip(fn () => $db->createDocument('sessions', document_fields($db, $group, 'sessions', $child)));
        $sessionSequences[$session['$id']] = (string) $stored->getSequence();
    }

    foreach (\is_array($user['tokens'] ?? null) ? $user['tokens'] : [] as $token) {
        if (!\is_array($token) || !\is_string($token['$id'] ?? null)) {
            throw new SeedFailure("{$projectId}/{$id}: invalid token");
        }
        $child = \array_merge($internal, $token, [
            '$id' => $token['$id'],
            'secret' => open_legacy($token['secret'] ?? ''),
        ]);
        $child = with_owner_permissions($child, $id);
        $authorization->skip(fn () => $db->createDocument('tokens', document_fields($db, $group, 'tokens', $child)));
    }

    foreach (\is_array($user['identities'] ?? null) ? $user['identities'] : [] as $identity) {
        if (!\is_array($identity) || !\is_string($identity['$id'] ?? null)) {
            throw new SeedFailure("{$projectId}/{$id}: invalid identity");
        }
        $child = with_identity_permissions(\array_merge($internal, decode_secrets($identity), ['$id' => $identity['$id']]), $id);
        $authorization->skip(fn () => $db->createDocument('identities', document_fields($db, $group, 'identities', $child)));
    }

    foreach (\is_array($user['targets'] ?? null) ? $user['targets'] : [] as $target) {
        if (!\is_array($target) || !\is_string($target['$id'] ?? null)) {
            throw new SeedFailure("{$projectId}/{$id}: invalid target");
        }
        $child = with_owner_permissions(\array_merge($internal, $target, ['$id' => $target['$id']]), $id);
        // A session target is deleted with its session by sessionInternalId
        // (Workers/Deletes.php), so link it to the session stored above.
        if (\is_string($target['sessionId'] ?? null) && isset($sessionSequences[$target['sessionId']])) {
            $child['sessionInternalId'] = $sessionSequences[$target['sessionId']];
        }
        $authorization->skip(fn () => $db->createDocument('targets', document_fields($db, $group, 'targets', $child)));
    }

    foreach (\is_array($user['authenticators'] ?? null) ? $user['authenticators'] : [] as $authenticator) {
        if (!\is_array($authenticator) || !\is_string($authenticator['$id'] ?? null)) {
            throw new SeedFailure("{$projectId}/{$id}: invalid authenticator");
        }
        $child = with_owner_permissions(\array_merge($internal, $authenticator, ['$id' => $authenticator['$id']]), $id);
        $authorization->skip(fn () => $db->createDocument('authenticators', document_fields($db, $group, 'authenticators', $child)));
    }

    foreach (\is_array($user['challenges'] ?? null) ? $user['challenges'] : [] as $challenge) {
        if (!\is_array($challenge) || !\is_string($challenge['$id'] ?? null)) {
            throw new SeedFailure("{$projectId}/{$id}: invalid challenge");
        }
        $child = with_owner_permissions(\array_merge($internal, $challenge, ['$id' => $challenge['$id']]), $id);
        $authorization->skip(fn () => $db->createDocument('challenges', document_fields($db, $group, 'challenges', $child)));
    }

    purge($db, $authorization, 'users', $id);
    echo "user {$projectId}/{$id}: loaded\n";
}

/**
 * A fixture's positive source sequence. Databases, collections and records all
 * carry one; it is stored on the metadata document and, for records, on the
 * row itself, so the reference answers with the same `$sequence` as the
 * candidate.
 */
function source_sequence(mixed $value, string $context): int
{
    if (\is_int($value) && $value > 0) {
        return $value;
    }
    if (\is_string($value) && $value !== '' && \ctype_digit($value) && (int) $value > 0) {
        return (int) $value;
    }

    throw new SeedFailure("{$context}: missing or invalid \$sequence");
}

function assert_seed_id(mixed $value, string $context): string
{
    if (!\is_string($value) || $value === '' || \strlen($value) > 36) {
        throw new SeedFailure("{$context}: invalid ID");
    }
    if (\preg_match('/^[A-Za-z0-9][A-Za-z0-9._-]*$/', $value) !== 1) {
        throw new SeedFailure("{$context}: invalid ID {$value}");
    }

    return $value;
}

function assert_database_type(mixed $value, string $context): string
{
    if (!\is_string($value) || !\in_array($value, [
        DATABASE_TYPE_LEGACY,
        DATABASE_TYPE_TABLESDB,
        DATABASE_TYPE_DOCUMENTSDB,
        DATABASE_TYPE_VECTORSDB,
    ], true)) {
        throw new SeedFailure("{$context}: unknown database type " . (\is_scalar($value) ? (string) $value : 'null'));
    }

    return $value;
}

/**
 * The metadata collection that holds collection definitions for a database
 * type, mirroring Databases/Http/Databases/Create::getDatabaseCollection().
 *
 * @return array<string, mixed>
 */
function database_metadata_definition(string $type): array
{
    $collections = Config::getParam('collections', []);
    $definition = $type === DATABASE_TYPE_VECTORSDB
        ? ($collections['vectorsdb']['collections'] ?? null)
        : ($collections['databases']['collections'] ?? null);
    if (!\is_array($definition) || !isset($definition['attributes'], $definition['indexes'])) {
        throw new SeedFailure("metadata collection definition missing for {$type}");
    }

    return $definition;
}

/**
 * Match Databases/Http/Databases/Create::getDatabaseDSN(): the legacy and
 * tables products keep collections on the project database; the dedicated
 * products resolve their own pool and store that DSN on the metadata row.
 */
function database_dsn(Document $project, string $type): string
{
    if ($type === DATABASE_TYPE_DOCUMENTSDB || $type === DATABASE_TYPE_VECTORSDB) {
        return Pool::dsn($type, (string) $project->getAttribute('region', 'default'), $project->getAttribute('database'));
    }

    return (string) $project->getAttribute('database');
}

function ensure_database_metadata_collection(Database $dbForProject, Document $database): void
{
    $definition = database_metadata_definition((string) $database->getAttribute('type', DATABASE_TYPE_LEGACY));
    try {
        $dbForProject->createCollection(Collection::create(
            id: 'database_' . $database->getSequence(),
            attributes: $definition['attributes'],
            indexes: $definition['indexes'],
        ));
    } catch (DuplicateException) {
        // A re-run keeps the schema the earlier pass created.
    }
}

/**
 * @param array<string, mixed> $record
 * @param array<string, Database> $databases
 */
function seed_database(
    Database $dbForPlatform,
    Provisioner $databaseFactory,
    Authorization $authorization,
    array &$databases,
    array $record,
): void {
    $projectId = $record['projectId'] ?? null;
    if (!\is_string($projectId) || $projectId === '') {
        throw new SeedFailure('database record has no projectId');
    }
    $database = $record['database'] ?? null;
    if (!\is_array($database)) {
        throw new SeedFailure("{$projectId}: database record has no database object");
    }

    $id = assert_seed_id($database['$id'] ?? null, "{$projectId}: database");
    $context = "{$projectId}/{$id}";
    $sequence = source_sequence($database['$sequence'] ?? null, $context);
    $type = assert_database_type($database['type'] ?? DATABASE_TYPE_LEGACY, $context);
    if ($type === DATABASE_TYPE_DOCUMENTSDB && \getenv('_APP_DOCUMENTSDB') !== 'enabled') {
        echo "database {$context}: warning: the reference has _APP_DOCUMENTSDB disabled; its HTTP routes will answer 403\n";
    }
    if ($type === DATABASE_TYPE_VECTORSDB && \getenv('_APP_VECTORSDB') !== 'enabled') {
        echo "database {$context}: warning: the reference has _APP_VECTORSDB disabled; its HTTP routes will answer 403\n";
    }

    [$dbForProject, , $project] = load_project_database(
        $dbForPlatform,
        $databaseFactory,
        $authorization,
        $databases,
        $projectId,
    );
    if ($project->isEmpty()) {
        throw new SeedFailure("{$context}: the console project cannot own a database");
    }

    $name = \is_string($database['name'] ?? null) && $database['name'] !== '' ? $database['name'] : $id;
    $description = \is_string($database['description'] ?? null) ? $database['description'] : '';
    $fields = [
        '$id' => $id,
        '$sequence' => (string) $sequence,
        '$createdAt' => \is_string($database['$createdAt'] ?? null) ? $database['$createdAt'] : null,
        '$updatedAt' => \is_string($database['$updatedAt'] ?? null) ? $database['$updatedAt'] : null,
        'name' => $name,
        'description' => $description,
        'enabled' => \is_bool($database['enabled'] ?? null) ? $database['enabled'] : true,
        'search' => \implode(' ', [$id, $name, $description]),
        'type' => $type,
        'database' => database_dsn($project, $type),
        'status' => \is_string($database['status'] ?? null) && $database['status'] !== ''
            ? $database['status']
            : 'ready',
    ];

    $document = document_fields($dbForProject, 'projects', 'databases', $fields);
    $existing = $authorization->skip(fn () => $dbForProject->getDocument('databases', $id));
    if (!$existing->isEmpty() && (string) $existing->getSequence() !== (string) $sequence) {
        throw new SeedFailure(
            "{$context}: already exists with sequence {$existing->getSequence()}, fixture says {$sequence}; use a fresh reference state",
        );
    }

    if ($existing->isEmpty()) {
        $created = $authorization->skip(fn () => $dbForProject->withPreserveSequence(
            true,
            fn () => $dbForProject->createDocument('databases', $document),
        ));
        preserved_sequences($dbForProject, 'databases', "{$context} metadata");
    } else {
        unset($fields['$sequence']);
        $created = $authorization->skip(fn () => $dbForProject->updateDocument(
            'databases',
            $id,
            document_fields($dbForProject, 'projects', 'databases', $fields),
        ));
    }

    ensure_database_metadata_collection($dbForProject, $created);
    purge($dbForProject, $authorization, 'databases', $id);
    echo "database {$context}: loaded\n";
}

/**
 * Normalise an attribute fixture into the metadata document the reference
 * stores and, for a physical attribute, the definition `Attribute::fromArray()`
 * understands. Relationship attributes keep their flattened options and are
 * created through `Database::createRelationship()` after every collection
 * exists.
 *
 * @param array<string, mixed> $attribute
 * @return array{metadata: array<string, mixed>, definition: array<string, mixed>|null, relationship: array<string, mixed>|null}
 */
function normalize_attribute(
    array $attribute,
    string $context,
    string $databaseId,
    string $databaseInternalId,
    string $collectionId,
    string $collectionInternalId,
): array {
    $key = assert_seed_id($attribute['key'] ?? null, "{$context}: attribute");
    $type = \is_string($attribute['type'] ?? null) ? \strtolower($attribute['type']) : '';
    if (!\in_array($type, [
        'string', 'varchar', 'text', 'mediumtext', 'longtext', 'integer', 'bigint', 'double',
        'float', 'boolean', 'datetime', 'point', 'linestring', 'polygon', 'email', 'url', 'ip',
        'enum', 'vector', 'object', 'relationship',
    ], true)) {
        throw new SeedFailure("{$context}/{$key}: unsupported attribute type {$type}");
    }
    // The float endpoint stores a `double` attribute; `float` is the name the
    // hand-authored fixtures use. Store the reference's type so the response
    // model and the physical column agree.
    if ($type === 'float') {
        $type = 'double';
    }
    // Format shorthands are string attributes with a format, as in
    // Databases/Http/Databases/Collections/Create::buildAttributeDocument().
    $typeShorthand = \in_array($type, [APP_DATABASE_ATTRIBUTE_EMAIL, APP_DATABASE_ATTRIBUTE_URL, APP_DATABASE_ATTRIBUTE_IP, APP_DATABASE_ATTRIBUTE_ENUM], true)
        ? $type
        : null;
    if ($typeShorthand !== null) {
        $type = 'string';
    }

    $size = \is_int($attribute['size'] ?? null) ? $attribute['size'] : 0;
    $required = \is_bool($attribute['required'] ?? null) ? $attribute['required'] : false;
    $signed = \is_bool($attribute['signed'] ?? null) ? $attribute['signed'] : true;
    $array = \is_bool($attribute['array'] ?? null) ? $attribute['array'] : false;
    $default = $attribute['default'] ?? null;
    $description = \is_string($attribute['description'] ?? null) ? $attribute['description'] : '';
    $status = \is_string($attribute['status'] ?? null) && $attribute['status'] !== ''
        ? $attribute['status']
        : 'available';
    $error = \is_string($attribute['error'] ?? null) ? $attribute['error'] : '';

    $format = \is_string($attribute['format'] ?? null) && $attribute['format'] !== '' ? $attribute['format'] : null;
    $formatOptions = \is_array($attribute['formatOptions'] ?? null) ? $attribute['formatOptions'] : [];
    if ($format === null && $typeShorthand !== null) {
        $format = $typeShorthand;
    }
    if ($format === null && \is_array($attribute['elements'] ?? null)) {
        $format = APP_DATABASE_ATTRIBUTE_ENUM;
        $formatOptions = ['elements' => \array_values($attribute['elements'])];
    }
    if ($format === null && \in_array($type, ['integer', 'bigint', 'float', 'double'], true)
        && (\array_key_exists('min', $attribute) || \array_key_exists('max', $attribute))) {
        $format = match ($type) {
            'integer' => APP_DATABASE_ATTRIBUTE_INT_RANGE,
            'bigint' => APP_DATABASE_ATTRIBUTE_BIGINT_RANGE,
            default => APP_DATABASE_ATTRIBUTE_FLOAT_RANGE,
        };
        $formatOptions = [
            'min' => $attribute['min'] ?? ($type === 'float' || $type === 'double' ? -\PHP_FLOAT_MAX : \PHP_INT_MIN),
            'max' => $attribute['max'] ?? ($type === 'float' || $type === 'double' ? \PHP_FLOAT_MAX : \PHP_INT_MAX),
        ];
    }

    $filters = \is_array($attribute['filters'] ?? null)
        ? \array_values(\array_filter($attribute['filters'], 'is_string'))
        : [];
    if (($attribute['encrypt'] ?? false) === true && !\in_array('encrypt', $filters, true)) {
        $filters[] = 'encrypt';
    }

    $options = \is_array($attribute['options'] ?? null) ? $attribute['options'] : [];
    $relationship = null;
    if ($type === 'relationship') {
        $relatedCollection = assert_seed_id($attribute['relatedCollection'] ?? null, "{$context}/{$key}: related collection");
        $relationType = $attribute['relationType'] ?? null;
        if (!\in_array($relationType, ['oneToOne', 'oneToMany', 'manyToOne', 'manyToMany'], true)) {
            throw new SeedFailure("{$context}/{$key}: invalid relationType");
        }
        $side = \is_string($attribute['side'] ?? null) && $attribute['side'] !== '' ? $attribute['side'] : 'parent';
        if (!\in_array($side, ['parent', 'child'], true)) {
            throw new SeedFailure("{$context}/{$key}: invalid relationship side");
        }
        $twoWayKey = assert_seed_id($attribute['twoWayKey'] ?? null, "{$context}/{$key}: twoWayKey");
        $onDelete = \is_string($attribute['onDelete'] ?? null) && $attribute['onDelete'] !== ''
            ? $attribute['onDelete']
            : RelationshipDeleteAction::Restrict->value;
        if (!\in_array($onDelete, [
            RelationshipDeleteAction::Cascade->value,
            RelationshipDeleteAction::Restrict->value,
            RelationshipDeleteAction::SetNull->value,
        ], true)) {
            throw new SeedFailure("{$context}/{$key}: invalid onDelete");
        }
        $options = [
            'relatedCollection' => $relatedCollection,
            'relationType' => $relationType,
            'twoWay' => \is_bool($attribute['twoWay'] ?? null) ? $attribute['twoWay'] : false,
            'twoWayKey' => $twoWayKey,
            'onDelete' => $onDelete,
            'side' => $side,
        ];
        $relationship = ['key' => $key] + $options;
    }

    $metadata = [
        '$id' => $databaseInternalId . '_' . $collectionInternalId . '_' . $key,
        'key' => $key,
        'description' => $description,
        'databaseInternalId' => $databaseInternalId,
        'databaseId' => $databaseId,
        'collectionInternalId' => $collectionInternalId,
        'collectionId' => $collectionId,
        'type' => $type,
        'status' => $status,
        'error' => $error,
        'size' => $size,
        'required' => $required,
        'signed' => $signed,
        'default' => $default,
        'array' => $array,
        'format' => $format ?? '',
        'formatOptions' => $formatOptions,
        'filters' => $filters,
        'options' => $options,
    ];
    foreach (['$createdAt', '$updatedAt'] as $field) {
        if (\is_string($attribute[$field] ?? null)) {
            $metadata[$field] = $attribute[$field];
        }
    }

    if ($type === 'relationship') {
        return ['metadata' => $metadata, 'definition' => null, 'relationship' => $relationship];
    }

    $definition = [
        'key' => $key,
        'type' => $type,
        'size' => $size,
        'required' => $required,
        'signed' => $signed,
        'default' => $default,
        'array' => $array,
        'format' => $format,
        'formatOptions' => $formatOptions,
        'filters' => $filters,
        'options' => $options === [] ? null : $options,
    ];

    return ['metadata' => $metadata, 'definition' => $definition, 'relationship' => null];
}

/**
 * @param array<string, mixed> $index
 */
function physical_index(array $index, string $context): DatabaseIndex
{
    $key = assert_seed_id($index['key'] ?? null, "{$context}: index");
    $type = \is_string($index['type'] ?? null) ? $index['type'] : 'key';
    $attributes = \is_array($index['attributes'] ?? null) ? \array_values(\array_filter($index['attributes'], 'is_string')) : [];
    if ($attributes === []) {
        throw new SeedFailure("{$context}/{$key}: index has no attributes");
    }
    $lengths = [];
    foreach (\is_array($index['lengths'] ?? null) ? $index['lengths'] : [] as $length) {
        $lengths[] = \is_int($length) ? $length : null;
    }
    $orders = [];
    foreach (\is_array($index['orders'] ?? null) ? $index['orders'] : [] as $order) {
        $orders[] = \is_string($order) && $order !== '' ? OrderDirection::from(\strtoupper($order)) : null;
    }

    return match ($type) {
        'key' => DatabaseIndex::key($key, $attributes, $lengths, $orders),
        'unique' => DatabaseIndex::unique($key, $attributes, $lengths, $orders),
        'fulltext' => DatabaseIndex::fulltext($key, $attributes),
        'trigram' => DatabaseIndex::trigram($key, $attributes),
        'object' => \count($attributes) === 1
            ? DatabaseIndex::object($key, $attributes[0])
            : throw new SeedFailure("{$context}/{$key}: object index needs exactly one attribute"),
        'spatial' => \count($attributes) === 1
            ? DatabaseIndex::spatial($key, $attributes[0], $orders[0] ?? null)
            : throw new SeedFailure("{$context}/{$key}: spatial index needs exactly one attribute"),
        default => throw new SeedFailure("{$context}/{$key}: unsupported index type {$type}"),
    };
}

/**
 * The data-plane database for a metadata row. The tenant factory applies the
 * same hooks the API request does (permissions, relationships, tenancy); dates
 * and sequences are preserved because fixtures carry the reference's values.
 *
 * @param array<string, Database> $tenants
 */
function data_database(
    Provisioner $databaseFactory,
    Authorization $authorization,
    array &$tenants,
    Document $project,
    Document $database,
): Database {
    $cacheKey = $project->getId() . '/' . $database->getId();
    if (isset($tenants[$cacheKey])) {
        return $tenants[$cacheKey];
    }

    $type = (string) $database->getAttribute('type', DATABASE_TYPE_LEGACY);
    $tenant = $databaseFactory->tenant($database, $project, preserveDates: true);
    $tenant->setPreserveSequence(true);

    if ($type === DATABASE_TYPE_DOCUMENTSDB || $type === DATABASE_TYPE_VECTORSDB) {
        try {
            $tenant->create();
        } catch (\Throwable $error) {
            // The metadata bootstrap is idempotent; an existing one is fine.
            if (!$tenant->collectionExists(Database::METADATA)) {
                throw new SeedFailure(
                    $database->getId() . ': cannot initialise the ' . $type . ' database: ' . $error->getMessage(),
                );
            }
        }
    }

    $tenants[$cacheKey] = $tenant;

    return $tenant;
}

/**
 * @param array<string, mixed> $record
 * @param array<string, Database> $databases
 * @param array<string, Database> $tenants
 * @param list<array<string, mixed>> $pendingRelationships
 */
function seed_collection(
    Database $dbForPlatform,
    Provisioner $databaseFactory,
    Authorization $authorization,
    array &$databases,
    array &$tenants,
    array &$pendingRelationships,
    array $record,
): void {
    $projectId = $record['projectId'] ?? null;
    if (!\is_string($projectId) || $projectId === '') {
        throw new SeedFailure('collection record has no projectId');
    }
    $collection = $record['collection'] ?? null;
    if (!\is_array($collection)) {
        throw new SeedFailure("{$projectId}: collection record has no collection object");
    }

    $id = assert_seed_id($collection['$id'] ?? null, "{$projectId}: collection");
    $databaseId = assert_seed_id($collection['databaseId'] ?? null, "{$projectId}/{$id}: database");
    $context = "{$projectId}/{$databaseId}/{$id}";
    $sequence = source_sequence($collection['$sequence'] ?? null, $context);

    [$dbForProject, , $project] = load_project_database(
        $dbForPlatform,
        $databaseFactory,
        $authorization,
        $databases,
        $projectId,
    );
    if ($project->isEmpty()) {
        throw new SeedFailure("{$context}: the console project cannot own a collection");
    }

    $database = $authorization->skip(fn () => $dbForProject->getDocument('databases', $databaseId));
    if ($database->isEmpty()) {
        throw new SeedFailure("{$context}: database {$databaseId} is not loaded; put its database fixture earlier in the plan");
    }
    $databaseType = assert_database_type($database->getAttribute('type', DATABASE_TYPE_LEGACY), $context);
    $databaseSequence = (string) $database->getSequence();
    $metadataCollection = 'database_' . $databaseSequence;

    $name = \is_string($collection['name'] ?? null) && $collection['name'] !== '' ? $collection['name'] : $id;
    $description = \is_string($collection['description'] ?? null) ? $collection['description'] : '';
    $permissions = \is_array($collection['$permissions'] ?? null)
        ? \array_values(\array_filter($collection['$permissions'], 'is_string'))
        : [];
    $permissions = DbPermission::aggregate($permissions) ?? [];
    $documentSecurity = \is_bool($collection['documentSecurity'] ?? null) ? $collection['documentSecurity'] : false;
    $enabled = \is_bool($collection['enabled'] ?? null) ? $collection['enabled'] : true;

    $fields = [
        '$id' => $id,
        '$sequence' => (string) $sequence,
        '$createdAt' => \is_string($collection['$createdAt'] ?? null) ? $collection['$createdAt'] : null,
        '$updatedAt' => \is_string($collection['$updatedAt'] ?? null) ? $collection['$updatedAt'] : null,
        '$permissions' => $permissions,
        'databaseInternalId' => $databaseSequence,
        'databaseId' => $databaseId,
        'name' => $name,
        'description' => $description,
        'enabled' => $enabled,
        'documentSecurity' => $documentSecurity,
        'search' => \implode(' ', [$id, $name, $description]),
    ];
    if ($databaseType === DATABASE_TYPE_VECTORSDB) {
        $dimension = $collection['dimension'] ?? null;
        if (!\is_int($dimension) || $dimension < 1) {
            throw new SeedFailure("{$context}: vector collection has no positive dimension");
        }
        $fields['dimension'] = $dimension;
    }

    $existing = $authorization->skip(fn () => $dbForProject->getDocument($metadataCollection, $id));
    if (!$existing->isEmpty() && (string) $existing->getSequence() !== (string) $sequence) {
        throw new SeedFailure(
            "{$context}: already exists with sequence {$existing->getSequence()}, fixture says {$sequence}; use a fresh reference state",
        );
    }
    if ($existing->isEmpty()) {
        $authorization->skip(fn () => $dbForProject->withPreserveSequence(
            true,
            fn () => $dbForProject->createDocument($metadataCollection, new Document($fields)),
        ));
        preserved_sequences($dbForProject, $metadataCollection, "{$context} metadata");
    } else {
        unset($fields['$sequence']);
        $authorization->skip(fn () => $dbForProject->updateDocument(
            $metadataCollection,
            $id,
            new Document($fields),
        ));
    }

    $physicalAttributes = [];
    $attributeDocuments = [];
    $relationships = [];
    foreach (\is_array($collection['attributes'] ?? null) ? $collection['attributes'] : [] as $attribute) {
        if (!\is_array($attribute)) {
            throw new SeedFailure("{$context}: attribute must be an object");
        }
        $normalized = normalize_attribute(
            $attribute,
            $context,
            $databaseId,
            $databaseSequence,
            $id,
            (string) $sequence,
        );
        $attributeDocuments[] = $normalized['metadata'];
        if ($normalized['definition'] !== null) {
            $physicalAttributes[] = DatabaseAttribute::fromArray($normalized['definition']);
        }
        if ($normalized['relationship'] !== null) {
            $relationships[] = $normalized['relationship'];
        }
    }

    $physicalIndexes = [];
    $indexDocuments = [];
    foreach (\is_array($collection['indexes'] ?? null) ? $collection['indexes'] : [] as $index) {
        if (!\is_array($index)) {
            throw new SeedFailure("{$context}: index must be an object");
        }
        $physicalIndexes[] = physical_index($index, $context);
        $key = (string) ($index['key'] ?? '');
        // The reference derives an index ID from the database and collection
        // sequences. Use the same formula instead of trusting the fixture's
        // `$id`: some hand-authored fixtures copy an `$id` from another
        // collection, which cannot be a distinct document in the reference's
        // `indexes` collection.
        $metadata = [
            '$id' => $databaseSequence . '_' . $sequence . '_' . $key,
            'key' => $key,
            'description' => \is_string($index['description'] ?? null) ? $index['description'] : '',
            'databaseInternalId' => $databaseSequence,
            'databaseId' => $databaseId,
            'collectionInternalId' => (string) $sequence,
            'collectionId' => $id,
            'type' => \is_string($index['type'] ?? null) ? $index['type'] : 'key',
            'status' => \is_string($index['status'] ?? null) && $index['status'] !== '' ? $index['status'] : 'available',
            'error' => \is_string($index['error'] ?? null) ? $index['error'] : '',
            'attributes' => \is_array($index['attributes'] ?? null) ? \array_values($index['attributes']) : [],
            'lengths' => \is_array($index['lengths'] ?? null) ? \array_values($index['lengths']) : [],
            'orders' => \is_array($index['orders'] ?? null) ? \array_values($index['orders']) : [],
        ];
        foreach (['$createdAt', '$updatedAt'] as $field) {
            if (\is_string($index[$field] ?? null)) {
                $metadata[$field] = $index[$field];
            }
        }
        $indexDocuments[] = $metadata;
    }

    $dataDb = data_database($databaseFactory, $authorization, $tenants, $project, $database);
    $physicalKey = $metadataCollection . '_collection_' . $sequence;

    // A plan can name several fixtures that describe the same collection (the
    // suite fixtures are snapshots of one collection at different moments).
    // Apply them as the API would across successive create/add calls: the
    // first definition creates the physical schema and later fixtures add the
    // attributes and indexes the earlier ones lack. Nothing is dropped, so a
    // record fixture written against any of the snapshots still loads.
    $existingDefinition = null;
    try {
        $existingDefinition = $authorization->skip(fn () => $dataDb->findCollection($physicalKey));
    } catch (\Throwable) {
        $existingDefinition = null;
    }

    if ($existingDefinition === null || $existingDefinition->isEmpty()) {
        $authorization->skip(fn () => $dataDb->createCollection(Collection::create(
            id: $physicalKey,
            attributes: $physicalAttributes,
            indexes: $physicalIndexes,
            permissions: $permissions,
            documentSecurity: $documentSecurity,
        )));
    } else {
        $presentAttributes = [];
        foreach ($existingDefinition->getAttribute('attributes', []) as $attribute) {
            if ($attribute instanceof Document && $attribute->getAttribute('key', '') !== '') {
                $presentAttributes[$attribute->getAttribute('key')] = true;
            }
        }
        $missingAttributes = \array_values(\array_filter(
            $physicalAttributes,
            fn (DatabaseAttribute $attribute): bool => !isset($presentAttributes[$attribute->key]),
        ));
        if ($missingAttributes !== []) {
            $authorization->skip(fn () => $dataDb->createAttributes($physicalKey, $missingAttributes));
        }

        $presentIndexes = [];
        foreach ($existingDefinition->getAttribute('indexes', []) as $index) {
            if ($index instanceof Document && $index->getAttribute('key', '') !== '') {
                $presentIndexes[$index->getAttribute('key')] = true;
            }
        }
        $missingIndexes = \array_values(\array_filter(
            $physicalIndexes,
            fn (DatabaseIndex $index): bool => !isset($presentIndexes[$index->key]),
        ));
        if ($missingIndexes !== []) {
            $authorization->skip(fn () => $dataDb->createIndexes($physicalKey, $missingIndexes));
        }
        if ($missingAttributes !== [] || $missingIndexes !== []) {
            echo "collection {$context}: extended existing schema with "
                . \count($missingAttributes) . ' attribute(s) and '
                . \count($missingIndexes) . " index(es)\n";
        }
    }

    foreach ($attributeDocuments as $attributeDocument) {
        $attributeId = (string) $attributeDocument['$id'];
        $stored = $authorization->skip(fn () => $dbForProject->getDocument('attributes', $attributeId));
        if ($stored->isEmpty()) {
            $authorization->skip(fn () => $dbForProject->createDocument(
                'attributes',
                document_fields($dbForProject, 'projects', 'attributes', $attributeDocument),
            ));
        }
    }
    foreach ($indexDocuments as $indexDocument) {
        $indexId = (string) $indexDocument['$id'];
        $stored = $authorization->skip(fn () => $dbForProject->getDocument('indexes', $indexId));
        if ($stored->isEmpty()) {
            $authorization->skip(fn () => $dbForProject->createDocument(
                'indexes',
                document_fields($dbForProject, 'projects', 'indexes', $indexDocument),
            ));
        }
    }

    foreach ($relationships as $relationship) {
        if ($relationship['side'] !== 'parent') {
            // The inverse side is created by createRelationship() when the
            // fixture's parent definition is applied.
            continue;
        }
        $pendingRelationships[] = [
            'projectId' => $projectId,
            'databaseId' => $databaseId,
            'dataDb' => $dataDb,
            'physicalKey' => $physicalKey,
            'relationship' => $relationship,
        ];
    }

    $authorization->skip(fn () => $dbForProject->purgeCachedDocument($metadataCollection, $id));
    $authorization->skip(fn () => $dataDb->purgeCachedCollection($physicalKey));
    echo "collection {$context}: loaded\n";
}

/**
 * @param list<array<string, mixed>> $pendingRelationships
 */
function flush_relationships(
    Database $dbForPlatform,
    Provisioner $databaseFactory,
    Authorization $authorization,
    array &$databases,
    string $projectId,
    string $databaseId,
    array &$pendingRelationships,
): void {
    if ($pendingRelationships === []) {
        return;
    }

    [$dbForProject, , $project] = load_project_database(
        $dbForPlatform,
        $databaseFactory,
        $authorization,
        $databases,
        $projectId,
    );
    $database = $authorization->skip(fn () => $dbForProject->getDocument('databases', $databaseId));
    if ($database->isEmpty()) {
        throw new SeedFailure("{$projectId}/{$databaseId}: database vanished before relationships were created");
    }
    $databaseSequence = (string) $database->getSequence();
    $metadataCollection = 'database_' . $databaseSequence;

    foreach ($pendingRelationships as $pending) {
        $definition = $pending['relationship'];
        $relatedCollectionId = $definition['relatedCollection'];
        $related = $authorization->skip(fn () => $dbForProject->getDocument($metadataCollection, $relatedCollectionId));
        if ($related->isEmpty()) {
            throw new SeedFailure(
                "{$projectId}/{$databaseId}/{$relatedCollectionId}: related collection for relationship {$definition['key']} is not loaded",
            );
        }
        $relatedPhysical = $metadataCollection . '_collection_' . $related->getSequence();
        $type = RelationshipType::from($definition['relationType']);
        $onDelete = RelationshipDeleteAction::from($definition['onDelete']);
        $builder = match ($type) {
            RelationshipType::OneToOne => Relationship::oneToOne(...),
            RelationshipType::OneToMany => Relationship::oneToMany(...),
            RelationshipType::ManyToOne => Relationship::manyToOne(...),
            RelationshipType::ManyToMany => Relationship::manyToMany(...),
        };
        $relationship = $builder(
            relatedCollection: $relatedPhysical,
            key: $definition['key'],
            twoWay: $definition['twoWay'],
            twoWayKey: $definition['twoWayKey'],
            onDelete: $onDelete,
        );
        try {
            $authorization->skip(fn () => $pending['dataDb']->createRelationship($pending['physicalKey'], $relationship));
        } catch (DuplicateException) {
            // A re-run already created the junction and both attribute sides.
        }
        $authorization->skip(fn () => $pending['dataDb']->purgeCachedCollection($pending['physicalKey']));
    }
}

/**
 * @param array<string, mixed> $record
 * @param array<string, Database> $databases
 * @param array<string, Database> $tenants
 */
function seed_record(
    Database $dbForPlatform,
    Provisioner $databaseFactory,
    Authorization $authorization,
    array &$databases,
    array &$tenants,
    array $record,
): void {
    $projectId = $record['projectId'] ?? null;
    if (!\is_string($projectId) || $projectId === '') {
        throw new SeedFailure('record has no projectId');
    }
    $document = $record['document'] ?? $record['row'] ?? null;
    if (!\is_array($document)) {
        throw new SeedFailure("{$projectId}: record has no document or row object");
    }

    $id = assert_seed_id($document['$id'] ?? null, "{$projectId}: record");
    $databaseId = assert_seed_id($document['$databaseId'] ?? null, "{$projectId}/{$id}: database");
    $collectionId = assert_seed_id(
        $document['$collectionId'] ?? $document['$tableId'] ?? null,
        "{$projectId}/{$id}: collection",
    );
    $context = "{$projectId}/{$databaseId}/{$collectionId}/{$id}";
    $sequence = source_sequence($document['$sequence'] ?? null, $context);

    [$dbForProject, , $project] = load_project_database(
        $dbForPlatform,
        $databaseFactory,
        $authorization,
        $databases,
        $projectId,
    );
    if ($project->isEmpty()) {
        throw new SeedFailure("{$context}: the console project cannot own a record");
    }

    $database = $authorization->skip(fn () => $dbForProject->getDocument('databases', $databaseId));
    if ($database->isEmpty()) {
        throw new SeedFailure("{$context}: database {$databaseId} is not loaded; put its database fixture earlier in the plan");
    }
    $databaseType = (string) $database->getAttribute('type', DATABASE_TYPE_LEGACY);
    $databaseSequence = (string) $database->getSequence();
    $collection = $authorization->skip(fn () => $dbForProject->getDocument('database_' . $databaseSequence, $collectionId));
    if ($collection->isEmpty()) {
        throw new SeedFailure("{$context}: collection {$collectionId} is not loaded; put its collection fixture earlier in the plan");
    }

    // The reference's relationship hook updates the inverse side and so needs
    // the inverse attribute. A one-way many-to-many relationship has none, and
    // writing its value raises "Attribute not found in schema" from inside the
    // hook. Fail with the fixture and key instead of that opaque error.
    foreach ($collection->getAttribute('attributes', []) as $attribute) {
        if (!$attribute instanceof Document || $attribute->getAttribute('type') !== 'relationship') {
            continue;
        }
        $key = (string) $attribute->getAttribute('key', '');
        if ($key === '' || empty($document[$key])) {
            continue;
        }
        $options = $attribute->getAttribute('options', []);
        if (!\is_array($options) || ($options['twoWay'] ?? false) !== true) {
            throw new SeedFailure(
                "{$context}: one-way relationship value '{$key}' is not supported by the reference write path",
            );
        }
    }

    // A DocumentsDB sequence is a UUIDv7 on MongoDB, not the integer the
    // fixtures export from the SQL products. The reference cannot store the
    // fixture value, so it assigns its own UUID and the campaign reports the
    // remaining difference; every other database type preserves the source
    // sequence.
    $preserveSequence = $databaseType !== DATABASE_TYPE_DOCUMENTSDB
        || \preg_match('/^[a-f0-9]{8}-[a-f0-9]{4}-7[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$/i', (string) ($document['$sequence'] ?? '')) === 1;
    if (!$preserveSequence) {
        echo "record {$context}: documentsdb assigns its own UUID sequence (fixture {$sequence} is not representable)\n";
    }

    $fields = [];
    foreach ($document as $key => $value) {
        if (!\is_string($key)) {
            continue;
        }
        if (\in_array($key, ['$id', '$sequence', '$createdAt', '$updatedAt', '$permissions'], true)) {
            $fields[$key] = $value;
            continue;
        }
        if (\str_starts_with($key, '$')) {
            continue;
        }
        $fields[$key] = $value;
    }
    $fields['$collection'] = $collectionId;
    if (!\array_key_exists('$permissions', $fields)) {
        $fields['$permissions'] = [];
    }
    if (!$preserveSequence) {
        unset($fields['$sequence']);
    }

    $dataDb = data_database($databaseFactory, $authorization, $tenants, $project, $database);
    $physicalKey = 'database_' . $databaseSequence . '_collection_' . $collection->getSequence();
    $documentObject = new Document($fields);

    try {
        $authorization->skip(function () use ($dataDb, $physicalKey, $id, $sequence, $preserveSequence, $documentObject) {
            $existing = $dataDb->getDocument($physicalKey, $id);
            if ($preserveSequence && !$existing->isEmpty() && (string) $existing->getSequence() !== (string) $sequence) {
                $dataDb->deleteDocument($physicalKey, $id);
                $existing = new Document();
            }

            $dataDb->withPreserveDates(true, fn () => $dataDb->withPreserveSequence(
                $preserveSequence,
                fn () => $existing->isEmpty()
                    ? $dataDb->createDocuments($physicalKey, [$documentObject])
                    : $dataDb->updateDocument($physicalKey, $id, $documentObject),
            ));
        });
    } catch (\Throwable $error) {
        throw new SeedFailure("{$context}: " . $error->getMessage(), 0, $error);
    }

    $authorization->skip(fn () => $dataDb->purgeCachedDocument($physicalKey, $id));
    if ($preserveSequence) {
        preserved_sequences($dataDb, $physicalKey, "{$projectId}/{$databaseId}/{$collectionId}");
    }
    echo "record {$context}: loaded\n";
}

/**
 * The per-bucket files collection definition, the same one
 * Storage/Http/Buckets/Create.php reads.
 *
 * @return array{attributes: array<mixed>, indexes: array<mixed>}
 */
function bucket_files_definition(): array
{
    $files = (Config::getParam('collections', [])['buckets'] ?? [])['files'] ?? null;
    if (!\is_array($files) || !isset($files['attributes'], $files['indexes'])) {
        throw new SeedFailure('files collection definition missing from collections.buckets');
    }

    return $files;
}

/**
 * @return list<string>
 */
function seed_permissions(mixed $value, string $context): array
{
    if (!\is_array($value) || !\array_is_list($value)) {
        throw new SeedFailure("{$context}: \$permissions must be a list");
    }
    foreach ($value as $permission) {
        if (!\is_string($permission) || $permission === '') {
            throw new SeedFailure("{$context}: \$permissions must hold non-empty strings");
        }
    }

    // The create routes aggregate `write` into create/update/delete before storing.
    return DbPermission::aggregate($value) ?? [];
}

function seed_bool(array $source, string $key, ?bool $default, string $context): bool
{
    $value = $source[$key] ?? $default;
    if (!\is_bool($value)) {
        throw new SeedFailure("{$context}: {$key} must be a boolean");
    }

    return $value;
}

/**
 * Load a project database for a storage record. The console project's buckets
 * live on the platform database and no fixture needs them, so they are refused.
 *
 * @param array<string, Database> $databases
 * @return array{0: Database, 1: Document}
 */
function storage_database(
    Database $dbForPlatform,
    Provisioner $databaseFactory,
    Authorization $authorization,
    array &$databases,
    mixed $projectId,
    string $kind,
): array {
    if (!\is_string($projectId) || $projectId === '') {
        throw new SeedFailure("{$kind} record has no projectId");
    }
    [$dbForProject, , $project] = load_project_database(
        $dbForPlatform,
        $databaseFactory,
        $authorization,
        $databases,
        $projectId,
    );
    if ($project->isEmpty()) {
        throw new SeedFailure("{$projectId}: the console project cannot own a storage {$kind}");
    }

    return [$dbForProject, $project];
}

/**
 * Create a bucket the way Storage/Http/Buckets/Create.php does: the `buckets`
 * document, then the `bucket_<sequence>` collection carrying the bucket
 * permissions and file-security flag. The fixture sequence and dates are kept.
 *
 * @param array<string, mixed> $record
 * @param array<string, Database> $databases
 */
function seed_bucket(
    Database $dbForPlatform,
    Provisioner $databaseFactory,
    Authorization $authorization,
    array &$databases,
    array $record,
): void {
    [$dbForProject] = storage_database(
        $dbForPlatform,
        $databaseFactory,
        $authorization,
        $databases,
        $record['projectId'] ?? null,
        'bucket',
    );
    $projectId = (string) $record['projectId'];
    $bucket = $record['bucket'] ?? null;
    if (!\is_array($bucket)) {
        throw new SeedFailure("{$projectId}: bucket record has no bucket object");
    }

    $id = assert_seed_id($bucket['$id'] ?? null, "{$projectId}: bucket");
    $context = "{$projectId}/{$id}";
    $sequence = source_sequence($bucket['$sequence'] ?? null, $context);
    $name = $bucket['name'] ?? null;
    if (!\is_string($name) || $name === '') {
        throw new SeedFailure("{$context}: bucket name is required");
    }
    $description = $bucket['description'] ?? '';
    if (!\is_string($description)) {
        throw new SeedFailure("{$context}: description must be a string");
    }
    $maximumFileSize = $bucket['maximumFileSize'] ?? null;
    if (!\is_int($maximumFileSize) || $maximumFileSize < 0) {
        throw new SeedFailure("{$context}: maximumFileSize must be a non-negative integer");
    }
    $extensions = $bucket['allowedFileExtensions'] ?? [];
    if (!\is_array($extensions) || !\array_is_list($extensions)) {
        throw new SeedFailure("{$context}: allowedFileExtensions must be a list");
    }
    foreach ($extensions as $extension) {
        if (!\is_string($extension)) {
            throw new SeedFailure("{$context}: allowedFileExtensions must hold strings");
        }
    }
    $compression = $bucket['compression'] ?? Compression::NONE;
    if (!\in_array($compression, [Compression::NONE, Compression::GZIP, Compression::ZSTD], true)) {
        throw new SeedFailure("{$context}: unsupported bucket compression " . \json_encode($compression));
    }
    $permissions = seed_permissions($bucket['$permissions'] ?? [], $context);
    $fileSecurity = seed_bool($bucket, 'fileSecurity', null, $context);

    $fields = [
        '$id' => $id,
        '$sequence' => (string) $sequence,
        '$createdAt' => \is_string($bucket['$createdAt'] ?? null) ? $bucket['$createdAt'] : null,
        '$updatedAt' => \is_string($bucket['$updatedAt'] ?? null) ? $bucket['$updatedAt'] : null,
        '$permissions' => $permissions,
        'name' => $name,
        'description' => $description,
        'maximumFileSize' => $maximumFileSize,
        'allowedFileExtensions' => $extensions,
        'fileSecurity' => $fileSecurity,
        'enabled' => seed_bool($bucket, 'enabled', null, $context),
        'compression' => $compression,
        'encryption' => seed_bool($bucket, 'encryption', null, $context),
        'antivirus' => seed_bool($bucket, 'antivirus', null, $context),
        'transformations' => seed_bool($bucket, 'transformations', true, $context),
        'stripMetadata' => seed_bool($bucket, 'stripMetadata', false, $context),
        'search' => \implode(' ', [$id, $name, $description]),
    ];
    $totalSize = $bucket['totalSize'] ?? 0;
    if ($totalSize !== 0) {
        // The reference computes totalSize from its files; a stored total is not representable.
        throw new SeedFailure("{$context}: totalSize {$totalSize} is not representable; the reference derives it from the bucket's files");
    }

    $existing = $authorization->skip(fn () => $dbForProject->getDocument('buckets', $id));
    if (!$existing->isEmpty() && (string) $existing->getSequence() !== (string) $sequence) {
        throw new SeedFailure(
            "{$context}: already exists with sequence {$existing->getSequence()}, fixture says {$sequence}; use a fresh reference state",
        );
    }
    if ($existing->isEmpty()) {
        $created = $authorization->skip(fn () => $dbForProject->withPreserveSequence(
            true,
            fn () => $dbForProject->createDocument('buckets', document_fields($dbForProject, 'projects', 'buckets', $fields)),
        ));
    } else {
        unset($fields['$sequence']);
        $created = $authorization->skip(fn () => $dbForProject->updateDocument(
            'buckets',
            $id,
            document_fields($dbForProject, 'projects', 'buckets', $fields),
        ));
    }

    $definition = bucket_files_definition();
    $collection = 'bucket_' . $created->getSequence();
    try {
        $authorization->skip(fn () => $dbForProject->createCollection(Collection::create(
            id: $collection,
            attributes: $definition['attributes'],
            indexes: $definition['indexes'],
            permissions: $permissions,
            documentSecurity: $fileSecurity,
        )));
    } catch (DuplicateException) {
        // A re-run keeps the schema and takes the fixture's access rules, as Buckets/Update.php does.
        $authorization->skip(fn () => $dbForProject->updateCollection(
            $collection,
            new CollectionUpdate(permissions: $permissions, documentSecurity: $fileSecurity),
        ));
    }

    purge($dbForProject, $authorization, 'buckets', $id);
    echo "bucket {$context}: loaded\n";
}

/**
 * Store a completed plaintext upload: the bytes go to the project's storage
 * device at the path Storage/Http/Buckets/Files/Create.php computes, and the
 * `bucket_<sequence>` document keeps the fixture ID, sequence, dates,
 * permissions, signature, MIME type, sizes and chunk counts.
 *
 * Encrypted, compressed and multi-chunk files are refused: their stored form
 * (segmented cipher key in the metadata, compressed bytes, multipart signature)
 * cannot be reproduced from a plaintext fixture without changing what the
 * reference would report.
 *
 * @param array<string, mixed> $record
 * @param array<string, Database> $databases
 */
function seed_file(
    Database $dbForPlatform,
    Provisioner $databaseFactory,
    Authorization $authorization,
    array &$databases,
    string $blobsDir,
    array $record,
): void {
    [$dbForProject] = storage_database(
        $dbForPlatform,
        $databaseFactory,
        $authorization,
        $databases,
        $record['projectId'] ?? null,
        'file',
    );
    $projectId = (string) $record['projectId'];
    $file = $record['file'] ?? null;
    if (!\is_array($file)) {
        throw new SeedFailure("{$projectId}: file record has no file object");
    }

    $id = assert_seed_id($file['$id'] ?? null, "{$projectId}: file");
    $bucketId = assert_seed_id($file['bucketId'] ?? null, "{$projectId}/{$id}: bucket");
    $context = "{$projectId}/{$bucketId}/{$id}";
    $sequence = source_sequence($file['$sequence'] ?? null, $context);

    $bucket = $authorization->skip(fn () => $dbForProject->getDocument('buckets', $bucketId));
    if ($bucket->isEmpty()) {
        throw new SeedFailure("{$context}: bucket {$bucketId} is not loaded; add its bucket record to a storage-sql fixture");
    }

    $name = $file['name'] ?? null;
    if (!\is_string($name) || $name === '') {
        throw new SeedFailure("{$context}: file name is required");
    }
    $folder = $file['folder'] ?? '';
    if ($folder === false || $folder === null) {
        $folder = '';
    }
    if (!\is_string($folder)) {
        throw new SeedFailure("{$context}: folder must be a string or false");
    }
    $chunksTotal = $file['chunksTotal'] ?? null;
    $chunksUploaded = $file['chunksUploaded'] ?? null;
    if (!\is_int($chunksTotal) || $chunksTotal < 1 || $chunksUploaded !== $chunksTotal) {
        throw new SeedFailure("{$context}: only completed uploads are importable (chunksUploaded must equal chunksTotal)");
    }
    if ($chunksTotal !== 1) {
        throw new SeedFailure(
            "{$context}: a {$chunksTotal}-chunk file is not representable; the reference local device signs a chunked plaintext file with the whole-file MD5, not the fixture's multipart signature",
        );
    }
    if (($file['encryption'] ?? false) !== false) {
        throw new SeedFailure("{$context}: encrypted files are not representable; the reference keeps its own segmented cipher key in the file metadata");
    }
    if (!\in_array($file['compression'] ?? Compression::NONE, ['', Compression::NONE], true)) {
        throw new SeedFailure("{$context}: compressed files are not representable; export the plaintext with compression=none");
    }
    if (!empty($record['customMetadata'] ?? $record['custom_metadata'] ?? [])) {
        throw new SeedFailure("{$context}: object custom metadata is not representable on the reference storage device");
    }
    $sizeOriginal = $file['sizeOriginal'] ?? null;
    if (!\is_int($sizeOriginal) || $sizeOriginal < 0 || ($file['sizeActual'] ?? null) !== $sizeOriginal) {
        throw new SeedFailure("{$context}: sizeOriginal and sizeActual must be the same plaintext size");
    }
    $mimeType = $file['mimeType'] ?? null;
    if (!\is_string($mimeType) || !\str_contains($mimeType, '/') || \preg_match('/[\x00-\x1f\x7f]/', $mimeType) === 1) {
        throw new SeedFailure("{$context}: invalid mimeType");
    }
    $signature = $file['signature'] ?? null;
    if (!\is_string($signature) || \preg_match('/^[a-f0-9]{32}$/i', $signature) !== 1) {
        throw new SeedFailure("{$context}: signature must be the MD5 of a single-chunk plaintext file");
    }

    $blob = $record['blob'] ?? null;
    if (!\is_string($blob) || $blob === '') {
        throw new SeedFailure("{$context}: missing blob path");
    }
    $staged = $blobsDir . '/' . \hash('sha256', $blob);
    if (!\is_file($staged)) {
        throw new SeedFailure("{$context}: blob {$blob} was not staged into the container");
    }
    $data = \file_get_contents($staged);
    if (!\is_string($data)) {
        throw new SeedFailure("{$context}: cannot read the staged blob");
    }
    if (\strlen($data) !== $sizeOriginal) {
        throw new SeedFailure("{$context}: blob has " . \strlen($data) . " bytes, fixture says {$sizeOriginal}");
    }
    $digest = \md5($data);
    if (\strtolower($signature) !== $digest) {
        throw new SeedFailure("{$context}: signature does not match the blob MD5");
    }
    $key = $file['key'] ?? null;
    if (\is_string($key) && $key !== $folder . $name) {
        // File::filter() derives key from folder and name; a different stored key is not representable.
        echo "file {$context}: warning: fixture key {$key} is not representable; the reference reports " . $folder . $name . "\n";
    }

    // Same root and path rule as the deviceForFiles resource and Files/Create.php.
    $device = getDevice(APP_STORAGE_UPLOADS . '/app-' . $projectId);
    $path = $device->getPath($id . '.' . \pathinfo($name, PATHINFO_EXTENSION));
    $path = \str_ireplace($device->getRoot(), $device->getRoot() . DIRECTORY_SEPARATOR . $bucket->getId(), $path);

    $collection = 'bucket_' . $bucket->getSequence();
    $existing = $authorization->skip(fn () => $dbForProject->getDocument($collection, $id));
    if (!$existing->isEmpty() && (string) $existing->getSequence() !== (string) $sequence) {
        throw new SeedFailure(
            "{$context}: already exists with sequence {$existing->getSequence()}, fixture says {$sequence}; use a fresh reference state",
        );
    }

    $etag = $device->write($path, new Stream($data), $mimeType);
    if ($etag !== '' && \strtolower(\trim($etag, '"')) !== $digest) {
        throw new SeedFailure("{$context}: storage device reported ETag {$etag} after writing the blob");
    }

    $fields = [
        '$id' => $id,
        '$sequence' => (string) $sequence,
        '$createdAt' => \is_string($file['$createdAt'] ?? null) ? $file['$createdAt'] : null,
        '$updatedAt' => \is_string($file['$updatedAt'] ?? null) ? $file['$updatedAt'] : null,
        '$permissions' => seed_permissions($file['$permissions'] ?? [], $context),
        'bucketId' => $bucket->getId(),
        'bucketInternalId' => (string) $bucket->getSequence(),
        'name' => $name,
        'folder' => $folder,
        'path' => $path,
        'signature' => $signature,
        'mimeType' => $mimeType,
        'sizeOriginal' => $sizeOriginal,
        'sizeActual' => $sizeOriginal,
        'algorithm' => Compression::NONE,
        'comment' => '',
        'chunksTotal' => $chunksTotal,
        'chunksUploaded' => $chunksUploaded,
        'openSSLVersion' => null,
        'openSSLCipher' => null,
        'openSSLTag' => null,
        'openSSLIV' => null,
        'search' => \implode(' ', [$id, $name]),
        'metadata' => ['content_type' => $mimeType],
    ];

    try {
        $authorization->skip(fn () => $dbForProject->withPreserveDates(true, fn () => $existing->isEmpty()
            ? $dbForProject->withPreserveSequence(true, fn () => $dbForProject->createDocument($collection, new Document($fields)))
            : $dbForProject->updateDocument($collection, $id, new Document(\array_diff_key($fields, ['$sequence' => true])))));
    } catch (\Throwable $error) {
        throw new SeedFailure("{$context}: " . $error->getMessage(), 0, $error);
    }

    purge($dbForProject, $authorization, $collection, $id);
    echo "file {$context}: loaded ({$sizeOriginal} bytes at {$path})\n";
}

/**
 * A file resource token as Tokens/Http/Tokens/Buckets/Files/Create.php writes
 * it. Fixtures carry no secret (the candidate signs a JWT from the token row),
 * so the reference gets a fresh one exactly as its create route would; the
 * manifests normalise `/secret`.
 *
 * @param array<string, mixed> $record
 * @param array<string, Database> $databases
 */
function seed_file_token(
    Database $dbForPlatform,
    Provisioner $databaseFactory,
    Authorization $authorization,
    array &$databases,
    array $record,
): void {
    [$dbForProject] = storage_database(
        $dbForPlatform,
        $databaseFactory,
        $authorization,
        $databases,
        $record['projectId'] ?? null,
        'token',
    );
    $projectId = (string) $record['projectId'];
    $token = $record['token'] ?? null;
    if (!\is_array($token)) {
        throw new SeedFailure("{$projectId}: file_token record has no token object");
    }
    $orphaned = $record['orphaned'] ?? false;
    if (!\is_bool($orphaned)) {
        throw new SeedFailure("{$projectId}: orphaned must be a boolean");
    }

    $id = assert_seed_id($token['$id'] ?? null, "{$projectId}: token");
    $context = "{$projectId}/{$id}";
    $sequence = source_sequence($token['$sequence'] ?? null, $context);
    if (($token['resourceType'] ?? null) !== TOKENS_RESOURCE_TYPE_FILES) {
        throw new SeedFailure("{$context}: only files resource tokens are supported");
    }
    $resourceId = $token['resourceId'] ?? null;
    $parts = \is_string($resourceId) ? \explode(':', $resourceId) : [];
    if (\count($parts) !== 2) {
        throw new SeedFailure("{$context}: resourceId must be <bucketId>:<fileId>");
    }
    [$bucketId, $fileId] = [assert_seed_id($parts[0], "{$context}: bucket"), assert_seed_id($parts[1], "{$context}: file")];
    $internal = $token['resourceInternalId'] ?? null;
    if (!\is_string($internal) || \preg_match('/^[1-9][0-9]*:[1-9][0-9]*$/', $internal) !== 1) {
        throw new SeedFailure("{$context}: resourceInternalId must be <bucketSequence>:<fileSequence>");
    }
    if (!$orphaned) {
        $bucket = $authorization->skip(fn () => $dbForProject->getDocument('buckets', $bucketId));
        $file = $bucket->isEmpty()
            ? new Document()
            : $authorization->skip(fn () => $dbForProject->getDocument('bucket_' . $bucket->getSequence(), $fileId));
        if ($file->isEmpty()) {
            throw new SeedFailure("{$context}: file {$bucketId}/{$fileId} is not loaded; add it to a storage-sql fixture or mark the token orphaned");
        }
        $actual = $bucket->getSequence() . ':' . $file->getSequence();
        if ($actual !== $internal) {
            throw new SeedFailure("{$context}: resourceInternalId {$internal} does not match the loaded file {$actual}");
        }
    }
    $date = function (string $key) use ($token, $context): ?string {
        $value = $token[$key] ?? null;
        if ($value === null || $value === '') {
            return null;
        }
        if (!\is_string($value)) {
            throw new SeedFailure("{$context}: {$key} must be a date string");
        }

        return $value;
    };

    $fields = [
        '$id' => $id,
        '$sequence' => (string) $sequence,
        '$createdAt' => $date('$createdAt'),
        '$updatedAt' => $date('$updatedAt'),
        '$permissions' => [],
        'resourceId' => $bucketId . ':' . $fileId,
        'resourceInternalId' => $internal,
        'resourceType' => TOKENS_RESOURCE_TYPE_FILES,
        'secret' => (new Token(128))->generate(),
        'expire' => $date('expire'),
        'accessedAt' => $date('accessedAt'),
    ];
    $existing = $authorization->skip(fn () => $dbForProject->getDocument('resourceTokens', $id));
    if (!$existing->isEmpty()) {
        throw new SeedFailure("{$context}: token already exists; use a fresh reference state");
    }
    $authorization->skip(fn () => $dbForProject->withPreserveSequence(
        true,
        fn () => $dbForProject->createDocument('resourceTokens', document_fields($dbForProject, 'projects', 'resourceTokens', $fields)),
    ));
    purge($dbForProject, $authorization, 'resourceTokens', $id);
    echo "token {$context}: loaded\n";
}

/**
 * Tables that received rows with an explicit fixture `$sequence`. Called with
 * a table to register it; called without arguments to list them.
 *
 * @return array<string, array{0: Database, 1: string, 2: string}>
 */
function preserved_sequences(?Database $db = null, string $collection = '', string $label = ''): array
{
    static $tables = [];
    if ($db !== null) {
        $tables[\spl_object_id($db) . '/' . $collection] ??= [$db, $collection, $label];
    }

    return $tables;
}

/**
 * PostgreSQL stores `$sequence` in an identity column (`_id`, GENERATED BY
 * DEFAULT AS IDENTITY). A row inserted with an explicit `_id` under
 * setPreserveSequence() does not advance the identity sequence, so the first
 * row the API creates afterwards would draw 1, 2, ... again: a lower
 * `$sequence` than every seeded row, or a duplicate key against one. Move each
 * registered table's sequence to MAX(_id) + 1, which is where a reference that
 * had created the same rows through its API would stand, and where the
 * candidate's SQLite rowid continues. MariaDB and MySQL advance AUTO_INCREMENT
 * past an explicit insert and MongoDB assigns its own ids, so only tables whose
 * adapter speaks PostgreSQL are changed; the statement runs through the
 * reference's own raw-statement API (`Database::query()`).
 */
function advance_preserved_sequences(Authorization $authorization): void
{
    foreach (preserved_sequences() as [$db, $collection, $label]) {
        $next = $authorization->skip(function () use ($db, $collection, $label): ?int {
            try {
                $schema = $db->schema();
            } catch (\Throwable) {
                return null;
            }
            if (!$schema instanceof PostgresSchema) {
                return null;
            }
            // SQL::qualifyTable() through Postgres::tableName(): "<schema>"."<namespace>_<collection>".
            $name = $db->getNamespace() . '_' . $db->getAdapter()->filter($collection);
            if (\strlen($name) > 63) {
                throw new SeedFailure("{$label}: table name {$name} exceeds PostgreSQL's identifier limit; cannot advance its sequence");
            }
            $table = '"' . \str_replace('"', '""', $db->getDatabase()) . '"."' . $name . '"';
            $column = '"' . Storage::SEQUENCE . '"';
            $rows = $db->query(new Statement(
                "SELECT setval(pg_get_serial_sequence(?, ?), COALESCE((SELECT MAX({$column}) FROM {$table}), 0) + 1, false) AS next",
                [$table, Storage::SEQUENCE],
            ));

            return (int) (($rows[0] ?? null)?->getAttribute('next') ?? 0);
        });
        if ($next === null) {
            continue;
        }
        if ($next < 1) {
            throw new SeedFailure("{$label}: could not advance the {$collection} sequence");
        }
        echo "sequence {$label} ({$collection}): next {$next}\n";
    }
}

/**
 * The plain value of a fixture variable. Historical exports carry secrets as
 * an `encryptedValue` Appwrite envelope; it is opened with the instance key
 * and written back through the reference's `encrypt` filter.
 *
 * @param array<string, mixed> $variable
 */
function variable_value(array $variable, string $context): string
{
    $encrypted = $variable['encryptedValue'] ?? null;
    if ($encrypted !== null) {
        $plain = open_legacy($encrypted);
        if (!\is_string($plain) || $plain === $encrypted) {
            throw new SeedFailure("{$context}: encryptedValue is not an Appwrite envelope");
        }

        return $plain;
    }
    $value = $variable['value'] ?? null;
    if (!\is_string($value)) {
        throw new SeedFailure("{$context}: variable has no string value");
    }

    return $value;
}

/**
 * Create or update one `variables` document, matching the write in
 * Functions|Sites|Project/Http/.../Variables/Create.php. The fixture's ID,
 * dates and secret flag are kept; `value` goes through the `encrypt` filter.
 *
 * @param array<string, mixed> $variable
 * @param list<string> $permissions
 */
function seed_variable(
    Database $dbForProject,
    Authorization $authorization,
    array $variable,
    string $resourceType,
    string $resourceId,
    string $resourceInternalId,
    array $permissions,
    string $context,
): void {
    $id = assert_seed_id($variable['$id'] ?? null, "{$context}: variable");
    $context = "{$context}/variables/{$id}";
    $key = $variable['key'] ?? null;
    if (!\is_string($key) || $key === '' || \strlen($key) > 255) {
        throw new SeedFailure("{$context}: invalid variable key");
    }
    foreach (['resourceType' => $resourceType, 'resourceId' => $resourceId] as $field => $expected) {
        $declared = $variable[$field] ?? null;
        if ($declared !== null && $declared !== $expected) {
            throw new SeedFailure("{$context}: {$field} is " . \json_encode($declared) . ", owner is " . \json_encode($expected));
        }
    }
    $secret = $variable['secret'] ?? false;
    if (!\is_bool($secret) && $secret !== null) {
        throw new SeedFailure("{$context}: secret must be a boolean");
    }
    $secret = $secret === true;
    $searchOwner = $resourceType === 'project' ? [$id, $key, 'project'] : [$id, $resourceId, $key, $resourceType];

    $fields = [
        '$id' => $id,
        '$permissions' => $permissions,
        'resourceInternalId' => $resourceInternalId,
        'resourceId' => $resourceId,
        'resourceType' => $resourceType,
        'key' => $key,
        'value' => variable_value($variable, $context),
        'secret' => $secret,
        'description' => \is_string($variable['description'] ?? null) ? $variable['description'] : '',
        'search' => \implode(' ', $searchOwner),
    ];
    foreach (['$createdAt', '$updatedAt'] as $field) {
        if (\is_string($variable[$field] ?? null) && $variable[$field] !== '') {
            $fields[$field] = $variable[$field];
        }
    }

    $existing = $authorization->skip(fn () => $dbForProject->getDocument('variables', $id));
    if ($existing->isEmpty()) {
        $authorization->skip(fn () => $dbForProject->createDocument('variables', new Document($fields)));
    } else {
        if ($existing->getAttribute('resourceType') !== $resourceType || $existing->getAttribute('resourceId') !== $resourceId) {
            throw new SeedFailure("{$context}: already exists for another resource; use a fresh reference state");
        }
        $authorization->skip(fn () => $dbForProject->updateDocument('variables', $id, new Document($fields)));
    }
    purge($dbForProject, $authorization, 'variables', $id);
}

/**
 * Project-level variables from a project fixture (`variables`, or the
 * historical `varsProject`), written like Project/Http/Project/Variables/Create.php.
 *
 * @param array<string, mixed> $record
 */
function seed_project_variables(Provisioner $databaseFactory, Authorization $authorization, Document $project, array $record): int
{
    $variables = $record['variables'] ?? $record['varsProject'] ?? [];
    if ($variables === null || $variables === []) {
        return 0;
    }
    if (!\is_array($variables) || !\array_is_list($variables)) {
        throw new SeedFailure("{$project->getId()}: variables must be an array");
    }
    $dbForProject = $databaseFactory->project($project);
    $dbForProject->setPreserveDates(true);
    foreach ($variables as $index => $variable) {
        if (!\is_array($variable)) {
            throw new SeedFailure("{$project->getId()}: variable {$index} must be an object");
        }
        seed_variable($dbForProject, $authorization, $variable, 'project', '', '', [], $project->getId());
    }

    return \count($variables);
}

/**
 * Upsert one document while keeping the fixture `$sequence`. A document that
 * already exists with another sequence fails, like the database seeders. When
 * the sequence is already taken by a different document of the same
 * collection, the fixture cannot be stored as written; `$collisionPolicy`
 * decides between failing and letting the reference assign its own sequence
 * (reported in the log, never silent).
 *
 * @param array<string, mixed> $fields
 */
function upsert_with_sequence(
    Database $db,
    Authorization $authorization,
    string $collection,
    array $fields,
    string $context,
    bool $allowSequenceReassignment = false,
): Document {
    $id = $fields['$id'];
    $sequence = isset($fields['$sequence']) ? (string) $fields['$sequence'] : null;
    $existing = $authorization->skip(fn () => $db->getDocument($collection, $id));
    if (!$existing->isEmpty()) {
        if ($sequence !== null && (string) $existing->getSequence() !== $sequence) {
            throw new SeedFailure(
                "{$context}: already exists with sequence {$existing->getSequence()}, fixture says {$sequence}; use a fresh reference state",
            );
        }
        unset($fields['$sequence']);
        $document = $authorization->skip(fn () => $db->updateDocument($collection, $id, new Document($fields)));
        purge($db, $authorization, $collection, $id);

        return $document;
    }

    if ($sequence !== null) {
        $taken = $authorization->skip(fn () => $db->findOne($collection, [Query::equal('$sequence', [$sequence])]));
        if (!$taken->isEmpty()) {
            if (!$allowSequenceReassignment) {
                throw new SeedFailure("{$context}: sequence {$sequence} is already used by {$collection}/{$taken->getId()}");
            }
            echo "{$context}: warning: sequence {$sequence} is already used by {$collection}/{$taken->getId()}; "
                . "the reference assigns its own (fixture collision, not representable)\n";
            unset($fields['$sequence']);
            $sequence = null;
        }
    }

    $document = new Document($fields);
    $created = $authorization->skip(fn () => $sequence === null
        ? $db->createDocument($collection, $document)
        : $db->withPreserveSequence(true, fn () => $db->createDocument($collection, $document)));
    purge($db, $authorization, $collection, $id);

    return $created;
}

/**
 * The team that owns a project. The project seeder stores the fixture's
 * `teamId` (empty for most synthetic projects) and links the owning team by
 * `teamInternalId`, so resolve the team from that sequence when needed.
 */
function project_team_id(Database $dbForPlatform, Authorization $authorization, Document $project): string
{
    $teamId = (string) $project->getAttribute('teamId', '');
    if ($teamId !== '') {
        return $teamId;
    }
    $sequence = (string) $project->getAttribute('teamInternalId', '');
    $team = $sequence === ''
        ? new Document()
        : $authorization->skip(fn () => $dbForPlatform->findOne('teams', [Query::equal('$sequence', [$sequence])]));
    if ($team->isEmpty()) {
        throw new SeedFailure("{$project->getId()}: project has no owning team");
    }

    return $team->getId();
}

/**
 * Defaults for fields a compute fixture leaves out. The candidate importer
 * (`compute_models::document`) fills an absent field with the reference
 * response model's default, so the reference seed uses the same rule:
 * `Response\Model\Func|Site|Deployment` defaults for every writable
 * attribute they describe. A `null` model default leaves the collection
 * default in place. The remaining linkage fields (`deploymentInternalId`,
 * `scheduleId`, repository IDs) start empty, as the create routes write them.
 *
 * @return array<string, mixed>
 */
function compute_defaults(string $collection): array
{
    $model = match ($collection) {
        'functions' => new \Appwrite\Utopia\Response\Model\Func(),
        'sites' => new \Appwrite\Utopia\Response\Model\Site(),
        'deployments' => new \Appwrite\Utopia\Response\Model\Deployment(),
        default => throw new SeedFailure("no response model for {$collection}"),
    };
    $writable = \array_flip(writable_keys('projects', $collection));
    $defaults = [];
    foreach ($model->getRules() as $key => $rule) {
        if (!isset($writable[$key]) || !\array_key_exists('default', $rule) || $rule['default'] === null) {
            continue;
        }
        $defaults[$key] = $rule['default'];
    }
    // The model has no date default: an empty string is not a datetime.
    foreach (['deploymentCreatedAt', 'latestDeploymentCreatedAt', 'buildStartedAt', 'buildEndedAt'] as $key) {
        if (($defaults[$key] ?? null) === '') {
            unset($defaults[$key]);
        }
    }

    $linkage = [
        'deploymentInternalId' => '',
        'installationInternalId' => '',
        'repositoryId' => '',
        'repositoryInternalId' => '',
        'scheduleInternalId' => '',
        'scheduleId' => '',
        'sourcePath' => '',
        'buildPath' => '',
    ];
    $defaults += \array_intersect_key($linkage, $writable);

    return $defaults;
}

/**
 * A `compute-sql` record: one function or site, its deployments and its
 * variables, written to the project database like the reference's create
 * routes would leave them. Sequences, dates, the active and latest deployment
 * links, screenshots and build metadata are kept; build artifacts are not
 * produced (no `sourcePath`/`buildPath` file exists on the reference device
 * unless the fixture names one), so executing, serving or downloading a seeded
 * deployment is outside what this adapter can make true.
 *
 * @param array<string, mixed> $record
 * @param array<string, Database> $databases
 */
function seed_compute(
    Database $dbForPlatform,
    Provisioner $databaseFactory,
    Authorization $authorization,
    array &$databases,
    array $record,
): void {
    $projectId = $record['projectId'] ?? null;
    if (!\is_string($projectId) || $projectId === '') {
        throw new SeedFailure('compute record has no projectId');
    }
    $kind = match ($record['resourceType'] ?? null) {
        'function', 'functions' => 'function',
        'site', 'sites' => 'site',
        default => throw new SeedFailure("{$projectId}: unknown compute resourceType " . \json_encode($record['resourceType'] ?? null)),
    };
    $collection = $kind . 's';
    $resource = $record['resource'] ?? null;
    if (!\is_array($resource)) {
        throw new SeedFailure("{$projectId}: compute record has no resource object");
    }
    $id = assert_seed_id($resource['$id'] ?? null, "{$projectId}: {$kind}");
    $context = "{$projectId}/{$collection}/{$id}";
    $sequence = source_sequence($resource['$sequence'] ?? null, $context);
    $builds = $record['deployments'] ?? [];
    if (!\is_array($builds) || !\array_is_list($builds)) {
        throw new SeedFailure("{$context}: deployments must be an array");
    }

    [$dbForProject, , $project] = load_project_database(
        $dbForPlatform,
        $databaseFactory,
        $authorization,
        $databases,
        $projectId,
    );
    if ($project->isEmpty()) {
        throw new SeedFailure("{$context}: the console project cannot own a {$kind}");
    }

    // Deployments first, so the resource can point at their stored sequence.
    $stored = [];
    foreach ($builds as $index => $build) {
        if (!\is_array($build)) {
            throw new SeedFailure("{$context}: deployment {$index} must be an object");
        }
        $buildId = assert_seed_id($build['$id'] ?? null, "{$context}: deployment {$index}");
        $buildContext = "{$projectId}/deployments/{$buildId}";
        $buildSequence = source_sequence($build['$sequence'] ?? null, $buildContext);
        if (($build['resourceId'] ?? null) !== $id) {
            throw new SeedFailure("{$buildContext}: resourceId does not name {$id}");
        }
        if ((string) source_sequence($build['resourceInternalId'] ?? null, $buildContext) !== (string) $sequence) {
            throw new SeedFailure("{$buildContext}: resourceInternalId does not match {$collection}/{$id} sequence {$sequence}");
        }
        $type = $build['resourceType'] ?? '';
        if ($type === null) {
            $type = '';
        }
        if (!\in_array($type, [$collection, ''], true) || ($type === '' && $kind !== 'function')) {
            throw new SeedFailure("{$buildContext}: resourceType " . \json_encode($type) . " does not belong to a {$kind}");
        }
        if (!\is_string($build['status'] ?? null) || $build['status'] === '' || \strlen($build['status']) > 16) {
            throw new SeedFailure("{$buildContext}: invalid status");
        }
        if (!\is_string($build['$createdAt'] ?? null) || $build['$createdAt'] === '') {
            throw new SeedFailure("{$buildContext}: missing \$createdAt");
        }

        $fields = compute_defaults('deployments');
        foreach (writable_keys('projects', 'deployments') as $key) {
            if (\array_key_exists($key, $build) && $build[$key] !== null) {
                $fields[$key] = $build[$key];
            }
        }
        $fields['resourceId'] = $id;
        $fields['resourceInternalId'] = (string) $sequence;
        $fields['resourceType'] = $type;
        // Deployments are readable by anyone with project access, as
        // Deployments::permissions() writes them.
        $fields['$permissions'] = [DbPermission::read(Role::any())];
        $fields['$id'] = $buildId;
        $fields['$sequence'] = (string) $buildSequence;
        foreach (['$createdAt', '$updatedAt'] as $field) {
            if (\is_string($build[$field] ?? null) && $build[$field] !== '') {
                $fields[$field] = $build[$field];
            }
        }
        $fields['$updatedAt'] ??= $fields['$createdAt'];

        $document = upsert_with_sequence($dbForProject, $authorization, 'deployments', $fields, $buildContext, true);
        if ($document->getAttribute('resourceInternalId') !== (string) $sequence) {
            throw new SeedFailure("{$buildContext}: already belongs to another resource; use a fresh reference state");
        }
        $stored[$buildId] = $document;
        echo "deployment {$buildContext}: loaded\n";
    }

    $fields = compute_defaults($collection);
    foreach (writable_keys('projects', $collection) as $key) {
        if (\array_key_exists($key, $resource) && $resource[$key] !== null) {
            $fields[$key] = $resource[$key];
        }
    }
    foreach (['execute', 'events', 'scopes', 'providerBranches', 'providerPaths'] as $key) {
        if (\array_key_exists($key, $fields) && (!\is_array($fields[$key]) || !\array_is_list($fields[$key]))) {
            throw new SeedFailure("{$context}: {$key} must be an array");
        }
    }
    foreach (['enabled', 'live', 'logging'] as $key) {
        if (!\is_bool($fields[$key])) {
            throw new SeedFailure("{$context}: {$key} must be a boolean");
        }
    }

    $active = \is_string($resource['deploymentId'] ?? null) ? $resource['deploymentId'] : '';
    if ($active !== '') {
        $deployment = $stored[$active]
            ?? $authorization->skip(fn () => $dbForProject->getDocument('deployments', $active));
        if ($deployment->isEmpty() || $deployment->getAttribute('resourceInternalId') !== (string) $sequence) {
            throw new SeedFailure("{$context}: active deployment {$active} is not one of its deployments");
        }
        $fields['deploymentId'] = $active;
        $fields['deploymentInternalId'] = (string) $deployment->getSequence();
    } else {
        $fields['deploymentId'] = '';
        $fields['deploymentInternalId'] = '';
    }

    // The latest deployment, its dates and the screenshots are taken from the
    // fixture only, never inferred from the deployment list: the candidate
    // importer reads the same fixture without inference, and an absent field
    // keeps the response-model default on both sides.
    $latestId = \is_string($resource['latestDeploymentId'] ?? null) ? $resource['latestDeploymentId'] : '';
    if ($latestId !== '') {
        $latest = $stored[$latestId]
            ?? $authorization->skip(fn () => $dbForProject->getDocument('deployments', $latestId));
        if ($latest->isEmpty() || $latest->getAttribute('resourceInternalId') !== (string) $sequence) {
            throw new SeedFailure("{$context}: latest deployment {$latestId} is not one of its deployments");
        }
        $fields['latestDeploymentInternalId'] = (string) $latest->getSequence();
    }

    $fields['search'] = \implode(' ', [
        $id,
        (string) $fields['name'],
        (string) $fields['description'],
        (string) ($kind === 'function' ? $fields['runtime'] : $fields['framework']),
    ]);
    $fields['$id'] = $id;
    $fields['$sequence'] = (string) $sequence;
    $fields['$permissions'] = [];
    foreach (['$createdAt', '$updatedAt'] as $field) {
        if (\is_string($resource[$field] ?? null) && $resource[$field] !== '') {
            $fields[$field] = $resource[$field];
        }
    }

    $document = upsert_with_sequence($dbForProject, $authorization, $collection, $fields, $context);

    if ($kind === 'function') {
        // Functions/Http/Functions/Create.php always creates the schedule;
        // Update.php keeps it active only for a scheduled, deployed function.
        $scheduleFields = [
            'region' => (string) $project->getAttribute('region', 'default'),
            'resourceType' => SCHEDULE_RESOURCE_TYPE_FUNCTION,
            'resourceId' => $id,
            'resourceInternalId' => (string) $document->getSequence(),
            'resourceUpdatedAt' => $document->getUpdatedAt(),
            'projectId' => $projectId,
            'projectInternalId' => (string) $project->getSequence(),
            'schedule' => (string) $document->getAttribute('schedule', ''),
            'interval' => (int) $document->getAttribute('interval', 0),
            'active' => ($document->getAttribute('schedule', '') !== '' || (int) $document->getAttribute('interval', 0) !== 0)
                && $document->getAttribute('deploymentId', '') !== '',
        ];
        $scheduleId = (string) $document->getAttribute('scheduleId', '');
        $schedule = $scheduleId === ''
            ? new Document()
            : $authorization->skip(fn () => $dbForPlatform->getDocument('schedules', $scheduleId));
        if ($schedule->isEmpty()) {
            $schedule = $authorization->skip(fn () => $dbForPlatform->createDocument('schedules', new Document(
                ($scheduleId === '' ? [] : ['$id' => $scheduleId]) + $scheduleFields,
            )));
        } else {
            $schedule = $authorization->skip(fn () => $dbForPlatform->updateDocument('schedules', $schedule->getId(), new Document($scheduleFields)));
        }
        // Linking the schedule is part of creating the function, not a later
        // edit: keep the fixture's update date.
        $document = $authorization->skip(fn () => $dbForProject->updateDocument('functions', $id, new Document([
            'scheduleId' => $schedule->getId(),
            'scheduleInternalId' => (string) $schedule->getSequence(),
            '$updatedAt' => $document->getUpdatedAt(),
        ])));
        purge($dbForProject, $authorization, 'functions', $id);
    }

    $variables = $resource['vars'] ?? [];
    if ($variables === null) {
        $variables = [];
    }
    if (!\is_array($variables) || !\array_is_list($variables)) {
        throw new SeedFailure("{$context}: vars must be an array");
    }
    $permissions = (new class () {
        use \Appwrite\Platform\Permission;
    })->getPermissions(project_team_id($dbForPlatform, $authorization, $project), $projectId);
    foreach ($variables as $index => $variable) {
        if (!\is_array($variable)) {
            throw new SeedFailure("{$context}: variable {$index} must be an object");
        }
        seed_variable(
            $dbForProject,
            $authorization,
            $variable,
            $kind,
            $id,
            (string) $document->getSequence(),
            $permissions,
            $context,
        );
    }

    echo "{$kind} {$context}: loaded with " . \count($builds) . ' deployment(s) and ' . \count($variables) . " variable(s)\n";
}

/**
 * A `rules-sql` record: one platform `rules` document, its certificate and its
 * DNS check rows, written like Proxy/Action::createRule() and
 * Proxy/Action::updateRecords(). The rule belongs to the reference project's
 * own sequence (the fixture's `projectInternalId` is the source instance's
 * value); deployment links must match the deployments the compute seeder
 * stored. `edgeRoutingEnabled` is a candidate routing switch with no
 * reference column and is ignored; a Cloudflare hostname binding has no
 * reference equivalent and is refused.
 *
 * @param array<string, mixed> $record
 * @param array<string, Database> $databases
 */
function seed_rule(
    Database $dbForPlatform,
    Provisioner $databaseFactory,
    Authorization $authorization,
    array &$databases,
    array $record,
): void {
    $projectId = $record['projectId'] ?? null;
    if (!\is_string($projectId) || $projectId === '' || $projectId === 'console') {
        throw new SeedFailure('rule record has no project');
    }
    $rule = $record['rule'] ?? null;
    if (!\is_array($rule)) {
        throw new SeedFailure("{$projectId}: rule record has no rule object");
    }
    $id = assert_seed_id($rule['$id'] ?? null, "{$projectId}: rule");
    $context = "{$projectId}/rules/{$id}";
    if (($record['cloudflareHostnameId'] ?? null) !== null) {
        throw new SeedFailure("{$context}: Cloudflare hostname bindings have no reference representation");
    }
    if (isset($rule['projectId']) && $rule['projectId'] !== $projectId) {
        throw new SeedFailure("{$context}: rule projectId differs from the record projectId");
    }
    $domain = \is_string($rule['domain'] ?? null) ? \strtolower($rule['domain']) : '';
    if ($domain === '') {
        throw new SeedFailure("{$context}: missing domain");
    }
    $type = $rule['type'] ?? null;
    if (!\in_array($type, ['api', 'redirect', 'deployment'], true)) {
        throw new SeedFailure("{$context}: invalid rule type");
    }
    $status = $rule['status'] ?? null;
    if (!\in_array($status, [RULE_STATUS_CREATED, RULE_STATUS_CERTIFICATE_GENERATING, RULE_STATUS_CERTIFICATE_GENERATION_FAILED, RULE_STATUS_VERIFIED], true)) {
        throw new SeedFailure("{$context}: invalid rule status");
    }
    $resourceType = \is_string($rule['deploymentResourceType'] ?? null) ? $rule['deploymentResourceType'] : '';
    if (!\in_array($resourceType, ['', 'function', 'site'], true)) {
        throw new SeedFailure("{$context}: invalid deployment resource type");
    }

    [$dbForProject, , $project] = load_project_database(
        $dbForPlatform,
        $databaseFactory,
        $authorization,
        $databases,
        $projectId,
    );

    $resourceId = \is_string($rule['deploymentResourceId'] ?? null) ? $rule['deploymentResourceId'] : '';
    $resourceInternalId = \is_string($rule['deploymentResourceInternalId'] ?? null) ? $rule['deploymentResourceInternalId'] : '';
    $deploymentId = \is_string($rule['deploymentId'] ?? null) ? $rule['deploymentId'] : '';
    $deploymentInternalId = \is_string($rule['deploymentInternalId'] ?? null) ? $rule['deploymentInternalId'] : '';
    if ($resourceType !== '' && $resourceId !== '') {
        $owner = $authorization->skip(fn () => $dbForProject->getDocument($resourceType . 's', $resourceId));
        if (!$owner->isEmpty()) {
            if ($resourceInternalId !== '' && $resourceInternalId !== (string) $owner->getSequence()) {
                throw new SeedFailure("{$context}: deploymentResourceInternalId {$resourceInternalId} differs from {$resourceType} {$resourceId} sequence {$owner->getSequence()}");
            }
            $resourceInternalId = (string) $owner->getSequence();
        }
    }
    if ($deploymentId !== '') {
        $deployment = $authorization->skip(fn () => $dbForProject->getDocument('deployments', $deploymentId));
        if (!$deployment->isEmpty()) {
            if ($deploymentInternalId !== '' && $deploymentInternalId !== (string) $deployment->getSequence()) {
                throw new SeedFailure("{$context}: deploymentInternalId {$deploymentInternalId} differs from deployment {$deploymentId} sequence {$deployment->getSequence()}");
            }
            if ($resourceId !== '' && $deployment->getAttribute('resourceId') !== $resourceId) {
                throw new SeedFailure("{$context}: deployment {$deploymentId} belongs to {$deployment->getAttribute('resourceId')}, not {$resourceId}");
            }
            $deploymentInternalId = (string) $deployment->getSequence();
        }
    }

    $certificate = $record['certificate'] ?? null;
    $certificateId = \is_string($rule['certificateId'] ?? null) ? $rule['certificateId'] : '';
    if ($certificate !== null) {
        if (!\is_array($certificate)) {
            throw new SeedFailure("{$context}: certificate must be an object");
        }
        $certificateFields = [
            'domain' => $domain,
            'logs' => \is_string($certificate['logs'] ?? null) ? $certificate['logs'] : '',
            'renewDate' => \is_string($certificate['renewDate'] ?? null) && $certificate['renewDate'] !== '' ? $certificate['renewDate'] : null,
            'expireDate' => \is_string($certificate['expireDate'] ?? null) && $certificate['expireDate'] !== '' ? $certificate['expireDate'] : null,
            'issueDate' => \is_string($certificate['issueDate'] ?? null) && $certificate['issueDate'] !== '' ? $certificate['issueDate'] : null,
            'status' => \is_string($certificate['status'] ?? null) ? $certificate['status'] : '',
            'attempts' => \is_int($certificate['attempts'] ?? null) ? $certificate['attempts'] : 0,
        ];
        $existing = $authorization->skip(fn () => $dbForPlatform->findOne('certificates', [Query::equal('domain', [$domain])]));
        $stored = $existing->isEmpty()
            ? $authorization->skip(fn () => $dbForPlatform->createDocument('certificates', new Document(
                ($certificateId === '' ? [] : ['$id' => $certificateId]) + $certificateFields,
            )))
            : $authorization->skip(fn () => $dbForPlatform->updateDocument('certificates', $existing->getId(), new Document($certificateFields)));
        $certificateId = $stored->getId();
    }

    $branch = \is_string($rule['deploymentVcsProviderBranch'] ?? null) ? $rule['deploymentVcsProviderBranch'] : '';
    $fields = [
        '$id' => $id,
        '$permissions' => [],
        'projectId' => $projectId,
        'projectInternalId' => (string) $project->getSequence(),
        'domain' => $domain,
        'type' => $type,
        'trigger' => \is_string($rule['trigger'] ?? null) ? $rule['trigger'] : '',
        'redirectUrl' => \is_string($rule['redirectUrl'] ?? null) ? $rule['redirectUrl'] : '',
        'redirectStatusCode' => \is_int($rule['redirectStatusCode'] ?? null)
            ? $rule['redirectStatusCode']
            : ($type === 'redirect' ? 301 : null),
        'deploymentResourceType' => $resourceType,
        'deploymentId' => $deploymentId,
        'deploymentInternalId' => $deploymentInternalId,
        'deploymentResourceId' => $resourceId,
        'deploymentResourceInternalId' => $resourceInternalId,
        'deploymentVcsProviderBranch' => $branch,
        'status' => $status,
        'certificateId' => $certificateId,
        'search' => \implode(' ', \array_filter([$id, $domain, $branch], fn (string $part) => $part !== '')),
        'owner' => \is_string($rule['owner'] ?? null) ? $rule['owner'] : '',
        'region' => \is_string($rule['region'] ?? null) && $rule['region'] !== ''
            ? $rule['region']
            : (string) $project->getAttribute('region', 'default'),
        'logs' => \is_string($rule['logs'] ?? null) ? $rule['logs'] : '',
    ];
    if (isset($rule['$sequence'])) {
        $fields['$sequence'] = (string) source_sequence($rule['$sequence'], $context);
    }
    foreach (['$createdAt', '$updatedAt'] as $field) {
        if (\is_string($rule[$field] ?? null) && $rule[$field] !== '') {
            $fields[$field] = $rule[$field];
        }
    }
    $taken = $authorization->skip(fn () => $dbForPlatform->findOne('rules', [Query::equal('domain', [$domain])]));
    if (!$taken->isEmpty() && $taken->getId() !== $id) {
        throw new SeedFailure("{$context}: domain {$domain} already belongs to rule {$taken->getId()}");
    }
    $stored = upsert_with_sequence($dbForPlatform, $authorization, 'rules', $fields, $context);

    $records = $rule['records'] ?? [];
    if (!\is_array($records) || !\array_is_list($records)) {
        throw new SeedFailure("{$context}: records must be an array");
    }
    foreach ($records as $index => $dns) {
        if (!\is_array($dns) || !\is_string($dns['type'] ?? null) || $dns['type'] === '') {
            throw new SeedFailure("{$context}: DNS record {$index} has no type");
        }
        $recordId = \is_string($dns['$id'] ?? null) && $dns['$id'] !== ''
            ? assert_seed_id($dns['$id'], "{$context}: DNS record {$index}")
            : \md5($stored->getSequence() . ':' . $dns['type']);
        $current = $dns['current'] ?? [];
        if (!\is_array($current) || !\array_is_list($current)) {
            throw new SeedFailure("{$context}: DNS record {$index} current must be an array");
        }
        $recordFields = [
            '$id' => $recordId,
            '$permissions' => [],
            'projectInternalId' => (string) $project->getSequence(),
            'ruleInternalId' => (string) $stored->getSequence(),
            'ruleId' => $id,
            'type' => $dns['type'],
            'name' => \is_string($dns['name'] ?? null) ? $dns['name'] : '',
            'expected' => \is_string($dns['expected'] ?? null) ? $dns['expected'] : '',
            'current' => \array_values(\array_filter($current, 'is_string')),
            'status' => \is_string($dns['status'] ?? null) ? $dns['status'] : '',
            'message' => \is_string($dns['message'] ?? null) ? $dns['message'] : '',
            'required' => ($dns['required'] ?? false) === true,
        ];
        foreach (['$createdAt', '$updatedAt'] as $field) {
            if (\is_string($dns[$field] ?? null) && $dns[$field] !== '') {
                $recordFields[$field] = $dns[$field];
            }
        }
        upsert_with_sequence($dbForPlatform, $authorization, 'ruleRecords', $recordFields, "{$context}/records/{$recordId}");
    }
    purge($dbForPlatform, $authorization, 'rules', $id);
    echo "rule {$context}: loaded ({$domain})\n";
}

/**
 * Loads one `transactions-sql` record: a `transactions` document and its
 * `transactionLogs`, as `Transactions/Create.php` and `Action::stage()` write
 * them. The fixture keeps `$createdAt`, `$updatedAt` and `expiresAt`; a missing
 * `type` is left to the attribute default (`legacy`), which is how the
 * reference reads a historical transaction without one. Like the candidate
 * importer, only `create` logs are accepted, and a transaction loaded again is
 * replaced together with its logs.
 *
 * @param array<string, mixed> $record
 * @param array<string, Database> $databases
 */
function seed_transaction(
    Database $dbForPlatform,
    Provisioner $databaseFactory,
    Authorization $authorization,
    array &$databases,
    array $record,
): void {
    $projectId = $record['projectId'] ?? null;
    if (!\is_string($projectId) || $projectId === '') {
        throw new SeedFailure('transaction record has no projectId');
    }
    $transaction = $record['transaction'] ?? null;
    $logs = $record['logs'] ?? [];
    if (!\is_array($transaction) || !\is_array($logs) || !\array_is_list($logs)) {
        throw new SeedFailure("{$projectId}: transaction record needs a transaction object and a logs list");
    }
    $id = assert_seed_id($transaction['$id'] ?? null, "{$projectId}: transaction");
    $context = "{$projectId}/transactions/{$id}";

    $status = $transaction['status'] ?? null;
    if (!\in_array($status, ['pending', 'committing', 'committed', 'failed'], true)) {
        throw new SeedFailure("{$context}: unknown status");
    }
    $operations = $transaction['operations'] ?? null;
    if (!\is_int($operations) || $operations < \count($logs)) {
        throw new SeedFailure("{$context}: operations must be an integer covering every log");
    }
    $type = $transaction['type'] ?? null;
    if ($type === '') {
        $type = null;
    }
    if ($type !== null && !\in_array($type, [DATABASE_TYPE_LEGACY, DATABASE_TYPE_TABLESDB, DATABASE_TYPE_DOCUMENTSDB, DATABASE_TYPE_VECTORSDB], true)) {
        throw new SeedFailure("{$context}: unknown type");
    }
    foreach (['$createdAt', '$updatedAt', 'expiresAt'] as $field) {
        if (!\is_string($transaction[$field] ?? null)) {
            throw new SeedFailure("{$context}: missing {$field}");
        }
    }
    $permissions = $transaction['$permissions'] ?? [];
    if (!\is_array($permissions) || \array_filter($permissions, fn ($permission) => !\is_string($permission)) !== []) {
        throw new SeedFailure("{$context}: invalid permissions");
    }

    [$dbForProject, , $project] = load_project_database(
        $dbForPlatform,
        $databaseFactory,
        $authorization,
        $databases,
        $projectId,
    );
    if ($project->isEmpty()) {
        throw new SeedFailure("{$context}: the console project cannot own a transaction");
    }

    $existing = $authorization->skip(fn () => $dbForProject->getDocument('transactions', $id));
    if (!$existing->isEmpty()) {
        $authorization->skip(fn () => $dbForProject->deleteDocuments('transactionLogs', [
            Query::equal('transactionInternalId', [(string) $existing->getSequence()]),
        ]));
        $authorization->skip(fn () => $dbForProject->deleteDocument('transactions', $id));
    }

    $stored = $authorization->skip(fn () => $dbForProject->createDocument('transactions', new Document([
        '$id' => $id,
        '$createdAt' => $transaction['$createdAt'],
        '$updatedAt' => $transaction['$updatedAt'],
        '$permissions' => \array_values($permissions),
        'status' => $status,
        'operations' => $operations,
        'expiresAt' => $transaction['expiresAt'],
        'type' => $type,
    ])));

    foreach ($logs as $position => $log) {
        $logContext = "{$context}/logs/" . ($position + 1);
        if (!\is_array($log) || ($log['action'] ?? null) !== 'create' || !\is_array($log['data'] ?? null)) {
            throw new SeedFailure("{$logContext}: only create logs with a data object are supported");
        }
        $databaseId = assert_seed_id($log['databaseId'] ?? null, "{$logContext}: database");
        $collectionId = assert_seed_id($log['collectionId'] ?? null, "{$logContext}: collection");
        $documentId = assert_seed_id($log['documentId'] ?? null, "{$logContext}: document");
        $data = $log['data'];
        if (isset($data['$id']) && $data['$id'] !== $documentId) {
            throw new SeedFailure("{$logContext}: data \$id differs from documentId");
        }
        $data['$id'] = $documentId;

        $database = $authorization->skip(fn () => $dbForProject->getDocument('databases', $databaseId));
        if ($database->isEmpty()) {
            throw new SeedFailure("{$logContext}: database {$databaseId} is not loaded; put its database fixture earlier in the plan");
        }
        $collection = $authorization->skip(
            fn () => $dbForProject->getDocument('database_' . $database->getSequence(), $collectionId),
        );
        if ($collection->isEmpty()) {
            throw new SeedFailure("{$logContext}: collection {$collectionId} is not loaded; put its collection fixture earlier in the plan");
        }

        $authorization->skip(fn () => $dbForProject->createDocument('transactionLogs', new Document([
            '$id' => \is_string($log['$id'] ?? null) ? $log['$id'] : Id::unique(),
            '$permissions' => [],
            'transactionInternalId' => (string) $stored->getSequence(),
            'databaseInternalId' => (string) $database->getSequence(),
            'collectionInternalId' => (string) $collection->getSequence(),
            'documentId' => $documentId,
            'action' => 'create',
            'data' => $data,
        ])));
    }

    $authorization->skip(fn () => $dbForProject->purgeCachedDocument('transactions', $id));
    echo "transaction {$context}: loaded with " . \count($logs) . " log(s)\n";
}

/**
 * Load one `devices-sql` record: the account-switching device document of
 * app/config/collections/common.php (`devices`). Sessions name their device by
 * `deviceId` in the user fixtures; the reference joins them on
 * `deviceInternalId` (the `subQueryDeviceSessions` filter), so this links them
 * after the device exists. The active session is kept only when exactly one
 * session of this device has that ID, like the `devices-sql` importer.
 *
 * @param array<string, mixed> $record
 * @param array<string, Database> $databases
 */
function seed_device(
    Database $dbForPlatform,
    Provisioner $databaseFactory,
    Authorization $authorization,
    array &$databases,
    array $record,
): void {
    $projectId = $record['projectId'] ?? null;
    if (!\is_string($projectId) || $projectId === '') {
        throw new SeedFailure('device record has no projectId');
    }
    $device = $record['device'] ?? null;
    if (!\is_array($device) || !\is_string($device['$id'] ?? null) || $device['$id'] === '') {
        throw new SeedFailure("{$projectId}: device record has no device \$id");
    }
    if (!\is_string($device['secret'] ?? null) || $device['secret'] === '') {
        throw new SeedFailure("{$projectId}/{$device['$id']}: device record has no secret digest");
    }

    [$db, $group] = load_project_database($dbForPlatform, $databaseFactory, $authorization, $databases, $projectId);
    $id = $device['$id'];
    $active = \is_string($device['activeSessionId'] ?? null) ? $device['activeSessionId'] : '';

    $document = document_fields($db, $group, 'devices', $device, [
        'activeSessionId' => '',
        'activeSessionInternalId' => '',
    ]);
    $document->removeAttribute('sessions');
    $existing = $authorization->skip(fn () => $db->getDocument('devices', $id));
    $created = $existing->isEmpty()
        ? $authorization->skip(fn () => $db->createDocument('devices', $document))
        : $authorization->skip(fn () => $db->updateDocument('devices', $id, $document));
    $sequence = (string) $created->getSequence();

    $held = $authorization->skip(fn () => $db->find('sessions', [
        Query::equal('deviceId', [$id]),
        Query::limit(APP_LIMIT_SUBQUERY),
    ]));
    $matches = [];
    foreach ($held as $session) {
        $authorization->skip(fn () => $db->updateDocument('sessions', $session->getId(), new Document([
            'deviceInternalId' => $sequence,
        ])));
        if ($active !== '' && $session->getId() === $active) {
            $matches[] = $session;
        }
    }
    if (\count($matches) === 1) {
        $authorization->skip(fn () => $db->updateDocument('devices', $id, new Document([
            'activeSessionId' => $matches[0]->getId(),
            'activeSessionInternalId' => (string) $matches[0]->getSequence(),
        ])));
    }
    $db->purgeCachedDocument('devices', $id);
}

/**
 * Messaging documents (`messaging-sql`): providers, topics, subscribers,
 * messages and MQTT push-ledger rows, written to the project database the way
 * Messaging/Http/{Providers,Topics,Topics/Subscribers,Messages}/Create.php
 * write them. The fixture sequence orders the inserts within a kind (no model
 * returns it), the search columns come from the reference's own
 * `providerSearch`/`topicSearch`/`messageSearch` filters, internal ids are
 * resolved from the loaded topic, target and user documents, and each topic's
 * `emailTotal`/`smsTotal`/`pushTotal` is recounted from its subscribers.
 *
 * @param list<array{record: array<string, mixed>, fixture: string, number: int}> $entries
 */
function seed_messaging(
    Database $dbForPlatform,
    Provisioner $databaseFactory,
    Authorization $authorization,
    array &$databases,
    array $entries,
): void {
    $kinds = ['provider' => [], 'topic' => [], 'subscriber' => [], 'message' => [], 'pushLedger' => []];
    foreach ($entries as $entry) {
        $record = $entry['record'];
        $found = null;
        foreach (\array_keys($kinds) as $kind) {
            if (\is_array($record[$kind] ?? null)) {
                $found = $kind;
                break;
            }
        }
        if ($found === null) {
            throw new SeedFailure("{$entry['fixture']} record {$entry['number']}: unsupported messaging record");
        }
        $kinds[$found][] = $entry;
    }

    $touched = [];
    foreach ($kinds as $kind => $kindEntries) {
        \usort($kindEntries, fn (array $a, array $b) => [
            (string) $a['record']['projectId'],
            (int) ($a['record'][$kind]['$sequence'] ?? 0),
        ] <=> [
            (string) $b['record']['projectId'],
            (int) ($b['record'][$kind]['$sequence'] ?? 0),
        ]);
        foreach ($kindEntries as ['record' => $record, 'fixture' => $fixture, 'number' => $number]) {
            try {
                $projectId = $record['projectId'] ?? null;
                if (!\is_string($projectId) || $projectId === '') {
                    throw new SeedFailure('messaging record has no projectId');
                }
                [$db, $group] = load_project_database($dbForPlatform, $databaseFactory, $authorization, $databases, $projectId);
                $source = $record[$kind];
                $id = assert_seed_id($source['$id'] ?? null, "{$projectId}: {$kind}");
                $context = "{$projectId}/{$kind}/{$id}";
                [$collection, $fields] = match ($kind) {
                    'provider' => ['providers', messaging_provider_fields($source, $context)],
                    'topic' => ['topics', \array_merge($source, ['description' => $source['description'] ?? ''])],
                    'subscriber' => ['subscribers', messaging_subscriber_fields($db, $authorization, $source, $context)],
                    'message' => ['messages', messaging_message_fields($source)],
                    'pushLedger' => ['pushLedger', messaging_ledger_fields($db, $authorization, $source, $context)],
                };
                unset($fields['$sequence']);
                $document = document_fields($db, $group, $collection, $fields);
                $document->removeAttribute('$sequence');
                $existing = $authorization->skip(fn () => $db->getDocument($collection, $id));
                $authorization->skip(fn () => $existing->isEmpty()
                    ? $db->createDocument($collection, $document)
                    : $db->updateDocument($collection, $id, $document));
                purge($db, $authorization, $collection, $id);
                if ($kind === 'subscriber') {
                    $touched[$projectId . '/' . $fields['topicId']] = [$db, $fields['topicId']];
                }
                echo "messaging {$context}: loaded\n";
            } catch (\Throwable $error) {
                throw new SeedFailure("{$fixture} record {$number}: " . $error->getMessage(), 0, $error);
            }
        }
    }

    foreach ($touched as [$db, $topicId]) {
        $topic = $authorization->skip(fn () => $db->getDocument('topics', $topicId));
        $totals = [];
        foreach (['email' => 'emailTotal', 'sms' => 'smsTotal', 'push' => 'pushTotal'] as $type => $attribute) {
            $totals[$attribute] = $authorization->skip(fn () => $db->count('subscribers', [
                Query::equal('topicInternalId', [(string) $topic->getSequence()]),
                Query::equal('providerType', [$type]),
            ]));
        }
        // A counter is not an edit: keep the fixture's update date.
        $totals['$updatedAt'] = $topic->getUpdatedAt();
        $authorization->skip(fn () => $db->skipFilters(
            fn () => $db->updateDocument('topics', $topicId, new Document($totals)),
            APP_TOPICS_SUBQUERIES,
        ));
        purge($db, $authorization, 'topics', $topicId);
    }
}

/**
 * @param array<string, mixed> $source
 * @return array<string, mixed>
 */
function messaging_provider_fields(array $source, string $context): array
{
    $credentials = $source['credentials'] ?? [];
    if (\is_string($credentials)) {
        $credentials = $credentials === '' ? [] : \json_decode($credentials, true, 512, JSON_THROW_ON_ERROR);
    } elseif (\is_array($credentials) && isset($credentials['method'])) {
        $credentials = \json_decode((string) open_legacy($credentials), true, 512, JSON_THROW_ON_ERROR);
    }
    if (!\is_array($credentials)) {
        throw new SeedFailure("{$context}: credentials must be an object");
    }

    return \array_merge($source, [
        'enabled' => \is_bool($source['enabled'] ?? null) ? $source['enabled'] : true,
        'credentials' => $credentials,
        'options' => \is_array($source['options'] ?? null) ? $source['options'] : [],
    ]);
}

/**
 * @param array<string, mixed> $source
 * @return array<string, mixed>
 */
function messaging_subscriber_fields(Database $db, Authorization $authorization, array $source, string $context): array
{
    $topic = $authorization->skip(fn () => $db->getDocument('topics', (string) ($source['topicId'] ?? '')));
    $target = $authorization->skip(fn () => $db->getDocument('targets', (string) ($source['targetId'] ?? '')));
    if ($topic->isEmpty() || $target->isEmpty()) {
        throw new SeedFailure("{$context}: topic or target is not loaded; seed users-sql before messaging-sql");
    }
    $owner = $authorization->skip(fn () => $db->getDocument('users', (string) $target->getAttribute('userId')));
    if ($owner->isEmpty()) {
        throw new SeedFailure("{$context}: the target's user is not loaded");
    }
    $type = (string) $target->getAttribute('providerType');

    return \array_merge($source, [
        '$permissions' => [
            DbPermission::read(Role::user($owner->getId())),
            DbPermission::delete(Role::user($owner->getId())),
        ],
        'topicId' => $topic->getId(),
        'topicInternalId' => (string) $topic->getSequence(),
        'targetId' => $target->getId(),
        'targetInternalId' => (string) $target->getSequence(),
        'userId' => $owner->getId(),
        'userInternalId' => (string) $owner->getSequence(),
        'providerType' => $type,
        'search' => \implode(' ', [$source['$id'], $target->getId(), $owner->getId(), $type]),
    ]);
}

/**
 * @param array<string, mixed> $source
 * @return array<string, mixed>
 */
function messaging_message_fields(array $source): array
{
    $data = $source['data'] ?? [];
    if (\is_string($data)) {
        $data = $data === '' ? [] : \json_decode($data, true, 512, JSON_THROW_ON_ERROR);
    }

    return \array_merge($source, [
        'data' => $data,
        'status' => \is_string($source['status'] ?? null) ? $source['status'] : 'processing',
        'deliveryErrors' => \is_array($source['deliveryErrors'] ?? null) ? $source['deliveryErrors'] : [],
    ]);
}

/**
 * @param array<string, mixed> $source
 * @return array<string, mixed>
 */
function messaging_ledger_fields(Database $db, Authorization $authorization, array $source, string $context): array
{
    $topic = $authorization->skip(fn () => $db->getDocument('topics', (string) ($source['topic'] ?? '')));
    if ($topic->isEmpty()) {
        throw new SeedFailure("{$context}: topic is not loaded");
    }
    $data = $source['data'] ?? [];
    if (\is_string($data)) {
        $data = \json_decode($data, true, 512, JSON_THROW_ON_ERROR);
    }
    $message = $authorization->skip(fn () => $db->getDocument('messages', (string) ($source['messageId'] ?? '')));

    return \array_merge($source, [
        'topicInternalId' => (string) $topic->getSequence(),
        'data' => $data,
        'messageInternalId' => $message->isEmpty() ? ($source['messageInternalId'] ?? null) : (string) $message->getSequence(),
    ]);
}

/**
 * Usage events and gauges (usage-seed.jsonl) written to the reference's own
 * usage store (ClickHouse) through the same `usageConnection` the API reads,
 * scoped to the project's sequence as `usageForProject` scopes them. The
 * candidate importer (`usage-sql`) stores the same records in D1.
 *
 * @param list<array{record: array<string, mixed>, fixture: string, number: int}> $entries
 */
function seed_usage(Database $dbForPlatform, Authorization $authorization, array $entries): void
{
    if ($entries === []) {
        return;
    }
    global $container;
    /** @var \Appwrite\Usage\Connection $connection */
    $connection = $container->get('usageConnection');
    if (!$connection->isEnabled()) {
        throw new SeedFailure('usage fixtures need _APP_USAGE_STATS enabled on the reference');
    }
    if (!$connection->isReady()) {
        $connection->setup();
    }
    $batches = [\Utopia\Usage\Usage::TYPE_EVENT => [], \Utopia\Usage\Usage::TYPE_GAUGE => []];
    foreach ($entries as ['record' => $record, 'fixture' => $fixture, 'number' => $number]) {
        $projectId = $record['projectId'] ?? null;
        if (!\is_string($projectId) || $projectId === '') {
            throw new SeedFailure("{$fixture} record {$number}: usage record has no projectId");
        }
        $project = $authorization->skip(fn () => $dbForPlatform->getDocument('projects', $projectId));
        if ($project->isEmpty()) {
            throw new SeedFailure("{$fixture} record {$number}: project {$projectId} is not loaded");
        }
        foreach ($batches as $type => $_) {
            $row = $record[$type] ?? null;
            if ($row === null) {
                continue;
            }
            if (!\is_array($row) || !\is_string($row['metric'] ?? null) || !\is_int($row['value'] ?? null) || !\is_string($row['time'] ?? null)) {
                throw new SeedFailure("{$fixture} record {$number}: {$type} needs metric, integer value and time");
            }
            $batches[$type][] = [
                'metric' => $row['metric'],
                'value' => $row['value'],
                'time' => $row['time'],
                'tags' => \is_array($row['dimensions'] ?? null) ? $row['dimensions'] : [],
                'tenant' => (string) $project->getSequence(),
            ];
        }
    }
    $usage = $connection->getUsage();
    foreach ($batches as $type => $metrics) {
        if ($metrics !== []) {
            $usage->addBatch($metrics, $type);
        }
    }
    echo 'usage: loaded ', \count($batches[\Utopia\Usage\Usage::TYPE_EVENT]), ' event(s) and ',
        \count($batches[\Utopia\Usage\Usage::TYPE_GAUGE]), " gauge(s)\n";
}

/**
 * Service documents (`alerts-sql`, `migrations-sql`, `videos-sql`,
 * `notifications-sql`, `reviews-sql`): monitors and their alerts, migration
 * jobs, videos, console notifications, review installations, repositories,
 * reviews with their findings and events, learnings, and advisor reports
 * with their insights. Each is written where the reference keeps it (the
 * platform database for monitors, alerts, notifications, installations,
 * repositories, reports and insights; the project database for the rest),
 * with the project, team, parent and resource internal ids resolved from the
 * loaded documents the way the reference's create paths set them. The fixture
 * sequence only orders the inserts: no model returns it, and the platform
 * collections are shared by every project.
 *
 * @param list<array{record: array<string, mixed>, fixture: string, number: int}> $entries
 */
function seed_services(
    Database $dbForPlatform,
    Provisioner $databaseFactory,
    Authorization $authorization,
    array &$databases,
    array $entries,
): void {
    $order = ['monitor', 'alert', 'migration', 'video', 'notification', 'installation', 'repository', 'review', 'learning', 'report'];
    $kinds = \array_fill_keys($order, []);
    foreach ($entries as $entry) {
        $found = null;
        foreach ($order as $kind) {
            if (\is_array($entry['record'][$kind] ?? null)) {
                $found = $kind;
                break;
            }
        }
        if ($found === null) {
            throw new SeedFailure("{$entry['fixture']} record {$entry['number']}: unsupported service record");
        }
        $kinds[$found][] = $entry;
    }

    foreach ($kinds as $kind => $kindEntries) {
        \usort($kindEntries, fn (array $a, array $b) => (int) ($a['record'][$kind]['$sequence'] ?? 0) <=> (int) ($b['record'][$kind]['$sequence'] ?? 0));
        foreach ($kindEntries as ['record' => $record, 'fixture' => $fixture, 'number' => $number]) {
            try {
                $projectId = $record['projectId'] ?? null;
                if (!\is_string($projectId) || $projectId === '') {
                    throw new SeedFailure("{$kind} record has no projectId");
                }
                $source = $record[$kind];
                $id = assert_seed_id($source['$id'] ?? null, "{$projectId}: {$kind}");
                $context = "{$projectId}/{$kind}/{$id}";
                // A notification is a console document that names its project.
                $owner = $kind === 'notification' ? (string) ($source['projectId'] ?? '') : $projectId;
                $project = $authorization->skip(fn () => $dbForPlatform->getDocument('projects', $owner));
                if ($project->isEmpty()) {
                    throw new SeedFailure("{$context}: project {$owner} is not loaded");
                }
                [$dbForProject] = database_for_project($dbForPlatform, $databaseFactory, $authorization, $databases, $owner);
                $scope = [
                    'projectId' => $project->getId(),
                    'projectInternalId' => (string) $project->getSequence(),
                    'teamId' => (string) $project->getAttribute('teamId', ''),
                    'teamInternalId' => (string) $project->getAttribute('teamInternalId', ''),
                    'region' => (string) $project->getAttribute('region', ''),
                ];
                $resource = fn (string $type, string $resourceId, mixed $fallback) => $type === 'project' && $resourceId === $project->getId()
                    ? (string) $project->getSequence()
                    : (string) $fallback;
                $platform = fn (string $collection, array $fields) => seed_service_document($dbForPlatform, $authorization, 'console', $collection, $fields);
                $local = fn (string $collection, array $fields) => seed_service_document($dbForProject, $authorization, 'projects', $collection, $fields);

                switch ($kind) {
                    case 'monitor':
                        $platform('monitors', \array_merge($source, $scope, [
                            'resourceInternalId' => $resource((string) ($source['resourceType'] ?? ''), (string) ($source['resourceId'] ?? ''), $source['resourceInternalId'] ?? ''),
                            'search' => \implode(' ', \array_filter([$id, $source['name'] ?? '', $source['metric'] ?? '', $source['resourceType'] ?? '', $source['resourceId'] ?? ''], fn ($part) => $part !== '')),
                        ]));
                        break;
                    case 'alert':
                        $monitor = $authorization->skip(fn () => $dbForPlatform->getDocument('monitors', (string) ($source['monitorId'] ?? '')));
                        if ($monitor->isEmpty()) {
                            throw new SeedFailure("{$context}: monitor {$source['monitorId']} is not loaded");
                        }
                        $platform('monitorAlerts', \array_merge($source, $scope, [
                            'monitorInternalId' => (string) $monitor->getSequence(),
                            'rules' => $source['rules'] ?? $monitor->getAttribute('rules', []),
                            'search' => \implode(' ', \array_filter([$id, $monitor->getId(), (string) ($source['name'] ?? ''), (string) ($source['metric'] ?? '')])),
                        ]));
                        break;
                    case 'migration':
                        $local('migrations', \array_merge($source, [
                            'search' => \implode(' ', \array_filter([$id, $source['source'] ?? '', $source['destination'] ?? ''])),
                        ]));
                        break;
                    case 'video':
                        $bucket = $authorization->skip(fn () => $dbForProject->getDocument('buckets', (string) ($source['bucketId'] ?? '')));
                        $file = $bucket->isEmpty()
                            ? new Document()
                            : $authorization->skip(fn () => $dbForProject->getDocument('bucket_' . $bucket->getSequence(), (string) ($source['fileId'] ?? '')));
                        $local('videos', \array_merge($source, [
                            'bucketInternalId' => $bucket->isEmpty() ? '' : (string) $bucket->getSequence(),
                            'fileInternalId' => $file->isEmpty() ? '' : (string) $file->getSequence(),
                            'search' => \implode(' ', [(string) ($source['fileId'] ?? ''), (string) ($source['name'] ?? '')]),
                        ]));
                        break;
                    case 'notification':
                        $user = (string) ($source['resourceType'] ?? '') === 'users'
                            ? $authorization->skip(fn () => $dbForPlatform->getDocument('users', (string) ($source['resourceId'] ?? '')))
                            : new Document();
                        $platform('notifications', \array_merge($source, [
                            'projectId' => $project->getId(),
                            'projectInternalId' => (string) $project->getSequence(),
                            'teamId' => ($source['teamId'] ?? '') !== '' ? $source['teamId'] : null,
                            'teamInternalId' => ($source['teamInternalId'] ?? '') !== '' ? $source['teamInternalId'] : null,
                            'resourceInternalId' => $user->isEmpty() ? (string) ($source['resourceInternalId'] ?? '') : (string) $user->getSequence(),
                            'parentResourceInternalId' => $resource(
                                ($source['parentResourceType'] ?? '') === 'projects' ? 'project' : '',
                                (string) ($source['parentResourceId'] ?? ''),
                                $source['parentResourceInternalId'] ?? '',
                            ),
                        ]));
                        break;
                    case 'installation':
                        $platform('installations', \array_merge($source, $scope));
                        break;
                    case 'repository':
                        $installation = $authorization->skip(fn () => $dbForPlatform->getDocument('installations', (string) ($source['installationId'] ?? '')));
                        $platform('repositories', \array_merge($source, $scope, [
                            'installationInternalId' => $installation->isEmpty() ? null : (string) $installation->getSequence(),
                            'resourceId' => $project->getId(),
                            'resourceInternalId' => (string) $project->getSequence(),
                            'resourceType' => RESOURCE_TYPE_REVIEWS,
                            'providerPullRequestIds' => $source['providerPullRequestIds'] ?? [],
                        ]));
                        break;
                    case 'review':
                    case 'learning':
                        $repository = $authorization->skip(fn () => $dbForPlatform->getDocument('repositories', (string) ($source['repositoryId'] ?? '')));
                        if ($repository->isEmpty()) {
                            throw new SeedFailure("{$context}: repository {$source['repositoryId']} is not loaded");
                        }
                        $linked = ['repositoryInternalId' => (string) $repository->getSequence()];
                        if ($kind === 'learning') {
                            $local('reviewLearnings', \array_merge($source, $linked));
                            break;
                        }
                        $review = $local('reviews', \array_merge($source, $linked));
                        $parent = ['reviewId' => $review->getId(), 'reviewInternalId' => (string) $review->getSequence()];
                        foreach (\is_array($record['findings'] ?? null) ? $record['findings'] : [] as $finding) {
                            $local('reviewFindings', \array_merge($finding, $parent));
                        }
                        foreach (\is_array($record['events'] ?? null) ? $record['events'] : [] as $event) {
                            $local('reviewEvents', \array_merge($event, $parent, [
                                'data' => \is_array($event['data'] ?? null) && $event['data'] !== [] ? $event['data'] : new \stdClass(),
                            ]));
                        }
                        break;
                    case 'report':
                        $report = $platform('reports', \array_merge($source, [
                            'projectId' => $project->getId(),
                            'projectInternalId' => (string) $project->getSequence(),
                            'summary' => $source['summary'] ?? '',
                        ]));
                        foreach (\is_array($record['insights'] ?? null) ? $record['insights'] : [] as $insight) {
                            $platform('insights', \array_merge($insight, [
                                'projectId' => $project->getId(),
                                'projectInternalId' => (string) $project->getSequence(),
                                'reportId' => $report->getId(),
                                'reportInternalId' => (string) $report->getSequence(),
                                'resourceInternalId' => $resource((string) ($insight['resourceType'] ?? ''), (string) ($insight['resourceId'] ?? ''), $insight['resourceSequence'] ?? ''),
                                'parentResourceInternalId' => isset($insight['parentResourceId'])
                                    ? $resource((string) ($insight['parentResourceType'] ?? ''), (string) $insight['parentResourceId'], $insight['parentResourceSequence'] ?? '')
                                    : null,
                            ]));
                        }
                        break;
                }
                echo "service {$context}: loaded\n";
            } catch (\Throwable $error) {
                throw new SeedFailure("{$fixture} record {$number}: " . $error->getMessage(), 0, $error);
            }
        }
    }
}

/**
 * Create or replace one service document; the database assigns the sequence.
 *
 * @param array<string, mixed> $fields
 */
function seed_service_document(Database $db, Authorization $authorization, string $group, string $collection, array $fields): Document
{
    $id = assert_seed_id($fields['$id'] ?? null, $collection);
    unset($fields['$sequence']);
    $document = document_fields($db, $group, $collection, $fields);
    $document->removeAttribute('$sequence');
    $existing = $authorization->skip(fn () => $db->getDocument($collection, $id));
    $stored = $authorization->skip(fn () => $existing->isEmpty()
        ? $db->createDocument($collection, $document)
        : $db->updateDocument($collection, $id, $document));
    purge($db, $authorization, $collection, $id);

    return $stored;
}

/**
 * Load one presence row into the project's `presenceLogs` collection, resolving the owner's
 * internal id like Presences\State::upsertForUser and hashing the permissions as
 * State::setPermissions does.
 *
 * @param array<string, mixed> $record
 */
function seed_presence(
    Database $dbForPlatform,
    Provisioner $databaseFactory,
    Authorization $authorization,
    array &$databases,
    array $record,
): void {
    $projectId = $record['projectId'] ?? null;
    $source = $record['presence'] ?? null;
    if (!\is_string($projectId) || $projectId === '' || !\is_array($source)) {
        throw new SeedFailure('presence record needs projectId and presence');
    }
    $id = assert_seed_id($source['$id'] ?? null, "{$projectId}: presence");
    $userId = assert_seed_id($source['userId'] ?? null, "{$projectId}/presence/{$id}: userId");
    [$dbForProject] = database_for_project($dbForPlatform, $databaseFactory, $authorization, $databases, $projectId);
    $user = $authorization->skip(fn () => $dbForProject->getDocument('users', $userId));
    if ($user->isEmpty()) {
        throw new SeedFailure("{$projectId}/presence/{$id}: user {$userId} is not loaded");
    }
    $permissions = \is_array($source['$permissions'] ?? null) ? $source['$permissions'] : [];
    $metadata = $source['metadata'] ?? [];
    seed_service_document($dbForProject, $authorization, 'projects', 'presenceLogs', \array_merge($source, [
        'userInternalId' => (string) $user->getSequence(),
        'metadata' => \is_array($metadata) && $metadata !== [] ? $metadata : new \stdClass(),
        'permissionsHash' => \md5(\json_encode($permissions)),
    ]));
}

/**
 * A `passkey-challenges-sql` record: one stored passkey ceremony, written as
 * `Appwrite\Auth\Passkey\Challenges::issue()` writes it (the `challenges`
 * collection of app/config/collections/common.php): its id, type, expiry and
 * the `passkey` object (version, relying-party fingerprint, binding, ceremony
 * state) kept as the fixture gives them, so `Challenges::consume()` checks the
 * same fields it checks for a ceremony the reference started itself. A
 * registration ceremony names its owner, resolved to the loaded user's
 * sequence; a usernameless sign-in has none (`userId` and `userInternalId`
 * null, as `issue()` stores them without a user).
 *
 * @param array<string, mixed> $record
 * @param array<string, Database> $databases
 */
function seed_passkey_challenge(
    Database $dbForPlatform,
    Provisioner $databaseFactory,
    Authorization $authorization,
    array &$databases,
    array $record,
): void {
    $projectId = $record['projectId'] ?? null;
    $source = $record['challenge'] ?? null;
    if (!\is_string($projectId) || $projectId === '' || !\is_array($source)) {
        throw new SeedFailure('passkey challenge record needs projectId and challenge');
    }
    $id = assert_seed_id($source['$id'] ?? null, "{$projectId}: passkey challenge");
    $type = $source['type'] ?? null;
    if (!\in_array($type, ['passkeyAuthentication', 'passkeyRegistration'], true)) {
        throw new SeedFailure("{$projectId}/challenges/{$id}: unknown type");
    }
    $passkey = $source['passkey'] ?? null;
    if (!\is_array($passkey) || ($passkey['version'] ?? null) !== 1 || !\is_string($passkey['relyingParty'] ?? null)
        || !\is_array($passkey['binding'] ?? null) || !\is_string($passkey['state'] ?? null)) {
        throw new SeedFailure("{$projectId}/challenges/{$id}: passkey needs version 1, relyingParty, binding and state");
    }
    if (!\is_string($source['expire'] ?? null) || $source['expire'] === '') {
        throw new SeedFailure("{$projectId}/challenges/{$id}: expire is required");
    }
    [$dbForProject] = database_for_project($dbForPlatform, $databaseFactory, $authorization, $databases, $projectId);
    $userId = $source['userId'] ?? null;
    $userInternalId = null;
    if ($userId !== null) {
        $userId = assert_seed_id($userId, "{$projectId}/challenges/{$id}: userId");
        $user = $authorization->skip(fn () => $dbForProject->getDocument('users', $userId));
        if ($user->isEmpty()) {
            throw new SeedFailure("{$projectId}/challenges/{$id}: user {$userId} is not loaded");
        }
        $userInternalId = $user->getSequence();
    }
    $document = new Document([
        '$id' => $id,
        'userId' => $userId,
        'userInternalId' => $userInternalId,
        'type' => $type,
        'expire' => $source['expire'],
        'passkey' => [
            'version' => 1,
            'relyingParty' => $passkey['relyingParty'],
            'binding' => $passkey['binding'],
            'state' => $passkey['state'],
        ],
    ]);
    $existing = $authorization->skip(fn () => $dbForProject->getDocument('challenges', $id));
    if (!$existing->isEmpty()) {
        $authorization->skip(fn () => $dbForProject->deleteDocument('challenges', $id));
    }
    $authorization->skip(fn () => $dbForProject->createDocument('challenges', $document));
}

/**
 * A `site-logs-sql` or `function-executions-sql` record: one historical
 * execution (a function execution or a site request log), written through the
 * reference's own execution store (`Appwrite\Execution\Store`, ClickHouse) the
 * way the executions worker and the router record one. The fixture keeps its
 * id, dates, sequence, status, request and logs; the resource and deployment
 * sequences are the ones the compute seeder stored. The store hides rows older
 * than `_APP_MAINTENANCE_RETENTION_EXECUTION`, which `run-ab-parity.sh` sets on
 * both sides.
 *
 * @param array<string, mixed> $record
 * @param array<string, Database> $databases
 */
function seed_execution(
    Database $dbForPlatform,
    Provisioner $databaseFactory,
    Authorization $authorization,
    array &$databases,
    array $record,
): void {
    global $container;
    $projectId = $record['projectId'] ?? null;
    $log = $record['log'] ?? null;
    if (!\is_string($projectId) || $projectId === '' || !\is_array($log)) {
        throw new SeedFailure('execution record needs projectId and log');
    }
    $id = assert_seed_id($log['$id'] ?? null, "{$projectId}: execution");
    $context = "{$projectId}/executions/{$id}";
    $collection = match ($log['resourceType'] ?? null) {
        'functions' => 'functions',
        'sites' => 'sites',
        default => throw new SeedFailure("{$context}: resourceType must be functions or sites"),
    };
    [$dbForProject, , $project] = load_project_database($dbForPlatform, $databaseFactory, $authorization, $databases, $projectId);
    if ($project->isEmpty()) {
        throw new SeedFailure("{$context}: the console project has no executions");
    }
    $resource = $authorization->skip(fn () => $dbForProject->getDocument($collection, (string) ($log['resourceId'] ?? '')));
    if ($resource->isEmpty()) {
        throw new SeedFailure("{$context}: {$collection}/{$log['resourceId']} is not seeded");
    }
    $deploymentInternalId = '';
    $deploymentId = (string) ($log['deploymentId'] ?? '');
    if ($deploymentId !== '') {
        $deployment = $authorization->skip(fn () => $dbForProject->getDocument('deployments', $deploymentId));
        $deploymentInternalId = $deployment->isEmpty() ? '' : (string) $deployment->getSequence();
    }
    $fields = [
        'trigger' => 'http',
        'requestHeaders' => [],
        'responseHeaders' => [],
        'responseBody' => '',
        'responseStatusCode' => 0,
        'logs' => '',
        'errors' => '',
        'duration' => 0,
        'scheduledAt' => null,
        '$permissions' => [],
    ];
    foreach ($log as $key => $value) {
        if ($key !== '$tenant' && $key !== '$collection') {
            $fields[$key] = $value;
        }
    }
    $fields['resourceInternalId'] = (string) $resource->getSequence();
    $fields['deploymentInternalId'] = $deploymentInternalId;
    $fields['$id'] = $id;
    $container->get('executionStore')->upsert($projectId, new Document($fields));
    echo "execution {$context}: loaded\n";
}

$failure = null;

run(function () use (&$failure): void {
    try {
        $planPath = \getenv('PARITY_SEED_PLAN') ?: throw new SeedFailure('PARITY_SEED_PLAN is not set');
        $fixturesDir = \getenv('PARITY_SEED_FIXTURES') ?: throw new SeedFailure('PARITY_SEED_FIXTURES is not set');
        if (!\is_file($planPath)) {
            throw new SeedFailure("plan not found: {$planPath}");
        }
        if (!\is_dir($fixturesDir)) {
            throw new SeedFailure("fixtures directory not found: {$fixturesDir}");
        }

        $entries = [
            'projects-sql' => [],
            'teams-sql' => [],
            'users-sql' => [],
            'databases-sql' => [],
            'collections-sql' => [],
            'records-sql' => [],
            'storage-sql' => [],
            'compute-sql' => [],
            'rules-sql' => [],
            'transactions-sql' => [],
            'devices-sql' => [],
            'messaging-sql' => [],
            'alerts-sql' => [],
            'migrations-sql' => [],
            'videos-sql' => [],
            'notifications-sql' => [],
            'reviews-sql' => [],
            'vcs-sql' => [],
            'site-logs-sql' => [],
            'function-executions-sql' => [],
            'presences-sql' => [],
            'passkey-challenges-sql' => [],
            'usage-sql' => [],
        ];
        $lines = \file($planPath, FILE_IGNORE_NEW_LINES);
        if ($lines === false) {
            throw new SeedFailure("cannot read plan: {$planPath}");
        }
        $recordNumber = 0;
        foreach ($lines as $line) {
            $line = \trim($line);
            if ($line === '' || \str_starts_with($line, '#')) {
                continue;
            }
            [$importer, $fixture] = \array_pad(\explode(':', $line, 2), 2, '');
            if (!isset($entries[$importer]) || $fixture === '') {
                throw new SeedFailure("unsupported plan line: {$line}");
            }
            if (\str_contains($fixture, '/') || \str_contains($fixture, '\\') || \str_contains($fixture, '..')) {
                throw new SeedFailure("fixture must be a plain file name: {$fixture}");
            }
            $path = $fixturesDir . '/' . $fixture;
            if (!\is_file($path)) {
                throw new SeedFailure("fixture not found: {$path}");
            }
            $fixtureLines = \file($path, FILE_IGNORE_NEW_LINES);
            if ($fixtureLines === false) {
                throw new SeedFailure("cannot read fixture: {$path}");
            }
            foreach ($fixtureLines as $fixtureLine) {
                $fixtureLine = \trim($fixtureLine);
                if ($fixtureLine === '') {
                    continue;
                }
                $recordNumber++;
                $entries[$importer][] = decode_record($fixtureLine, $recordNumber, $fixture);
            }
            echo "plan: {$importer}:{$fixture}\n";
        }
        // An overlay plan (PARITY_SEED_OVERLAY=1, run-ab-parity.sh's per-partition
        // `ab-programs.json` overlays) updates resources of projects seeded
        // earlier and carries no project record of its own.
        if ($entries['projects-sql'] === [] && \getenv('PARITY_SEED_OVERLAY') !== '1') {
            throw new SeedFailure('the plan contains no project records');
        }

        global $register;
        $pools = $register->get('pools');
        $cache = $register->get('cache');
        $authorization = new Authorization();
        $authorization->disable();
        $factory = $register->get('databaseFactory');
        $databaseFactory = $factory($pools, $cache, $authorization);
        /** @var Database $dbForPlatform */
        $dbForPlatform = $databaseFactory->platform(metadata: [
            'host' => \gethostname(),
            'project' => 'console',
        ]);
        $dbForPlatform->setPreserveDates(true);

        $poolsDatabase = Config::getParam('pools-database', []);
        if (!\is_array($poolsDatabase) || $poolsDatabase === []) {
            throw new SeedFailure('pools-database is empty: cannot choose a project database');
        }
        $dsn = (string) $poolsDatabase[0];

        $platformTeams = [];
        $seen = [];
        foreach ($entries['projects-sql'] as ['record' => $record, 'number' => $number]) {
            $id = $record['$id'];
            if (isset($seen[$id])) {
                echo "project {$id}: duplicate in plan (record {$number}), updating\n";
            }
            $seen[$id] = true;
            seed_project($dbForPlatform, $databaseFactory, $authorization, $record, $dsn, $platformTeams);
            echo "project {$id}: loaded\n";
        }

        $databases = [];
        $teams = [];
        $tenants = [];
        $pendingRelationships = [];

        foreach ($entries['databases-sql'] as ['record' => $record, 'fixture' => $fixture]) {
            try {
                seed_database($dbForPlatform, $databaseFactory, $authorization, $databases, $record);
            } catch (SeedFailure $error) {
                throw new SeedFailure("{$fixture}: " . $error->getMessage(), 0, $error);
            } catch (\Throwable $error) {
                throw new SeedFailure("{$fixture}: " . $error->getMessage(), 0, $error);
            }
        }

        foreach ($entries['collections-sql'] as ['record' => $record, 'fixture' => $fixture]) {
            try {
                seed_collection(
                    $dbForPlatform,
                    $databaseFactory,
                    $authorization,
                    $databases,
                    $tenants,
                    $pendingRelationships,
                    $record,
                );
            } catch (SeedFailure $error) {
                throw new SeedFailure("{$fixture}: " . $error->getMessage(), 0, $error);
            } catch (\Throwable $error) {
                throw new SeedFailure("{$fixture}: " . $error->getMessage(), 0, $error);
            }
        }

        // Relationships need both physical collections. They are applied after
        // every collection fixture, not as each collection is created, so a
        // fixture that lists the parent collection first still works.
        $relationshipsByScope = [];
        foreach ($pendingRelationships as $pending) {
            $relationshipsByScope[$pending['projectId'] . '/' . $pending['databaseId']][] = $pending;
        }
        foreach ($relationshipsByScope as $scope => $scoped) {
            [$projectId, $databaseId] = \explode('/', $scope, 2);
            try {
                flush_relationships(
                    $dbForPlatform,
                    $databaseFactory,
                    $authorization,
                    $databases,
                    $projectId,
                    $databaseId,
                    $scoped,
                );
            } catch (SeedFailure $error) {
                throw new SeedFailure("relationships in {$scope}: " . $error->getMessage(), 0, $error);
            } catch (\Throwable $error) {
                throw new SeedFailure("relationships in {$scope}: " . $error->getMessage(), 0, $error);
            }
        }

        foreach ($entries['records-sql'] as ['record' => $record, 'fixture' => $fixture]) {
            try {
                seed_record($dbForPlatform, $databaseFactory, $authorization, $databases, $tenants, $record);
            } catch (SeedFailure $error) {
                throw new SeedFailure("{$fixture}: " . $error->getMessage(), 0, $error);
            } catch (\Throwable $error) {
                throw new SeedFailure("{$fixture}: " . $error->getMessage(), 0, $error);
            }
        }

        foreach ($entries['transactions-sql'] as ['record' => $record, 'fixture' => $fixture]) {
            try {
                seed_transaction($dbForPlatform, $databaseFactory, $authorization, $databases, $record);
            } catch (\Throwable $error) {
                throw new SeedFailure("{$fixture}: " . $error->getMessage(), 0, $error);
            }
        }

        // Functions and sites before rules: a rule's deployment link is checked
        // against the deployment the compute seeder stored.
        foreach ($entries['compute-sql'] as ['record' => $record, 'fixture' => $fixture]) {
            try {
                seed_compute($dbForPlatform, $databaseFactory, $authorization, $databases, $record);
            } catch (\Throwable $error) {
                throw new SeedFailure("{$fixture}: " . $error->getMessage(), 0, $error);
            }
        }
        foreach ($entries['rules-sql'] as ['record' => $record, 'fixture' => $fixture]) {
            try {
                seed_rule($dbForPlatform, $databaseFactory, $authorization, $databases, $record);
            } catch (\Throwable $error) {
                throw new SeedFailure("{$fixture}: " . $error->getMessage(), 0, $error);
            }
        }

        // Historical executions and site logs follow their resources: the
        // store row carries the resource and deployment sequences.
        foreach (\array_merge($entries['site-logs-sql'], $entries['function-executions-sql']) as ['record' => $record, 'fixture' => $fixture, 'number' => $number]) {
            try {
                seed_execution($dbForPlatform, $databaseFactory, $authorization, $databases, $record);
            } catch (\Throwable $error) {
                throw new SeedFailure("{$fixture} record {$number}: " . $error->getMessage(), 0, $error);
            }
        }

        advance_preserved_sequences($authorization);

        foreach ($entries['teams-sql'] as ['record' => $record]) {
            seed_team($dbForPlatform, $databaseFactory, $authorization, $databases, $record);
        }
        foreach ($entries['users-sql'] as ['record' => $record]) {
            seed_user($dbForPlatform, $databaseFactory, $authorization, $databases, $teams, $record);
        }
        // Devices follow users: their sessions must exist to be linked.
        foreach ($entries['devices-sql'] as ['record' => $record, 'fixture' => $fixture]) {
            try {
                seed_device($dbForPlatform, $databaseFactory, $authorization, $databases, $record);
            } catch (\Throwable $error) {
                throw new SeedFailure("{$fixture}: " . $error->getMessage(), 0, $error);
            }
        }
        // Presences follow users: each row names its owner's internal id.
        foreach ($entries['presences-sql'] as ['record' => $record, 'fixture' => $fixture, 'number' => $number]) {
            try {
                seed_presence($dbForPlatform, $databaseFactory, $authorization, $databases, $record);
            } catch (\Throwable $error) {
                throw new SeedFailure("{$fixture} record {$number}: " . $error->getMessage(), 0, $error);
            }
        }
        // Passkey ceremonies follow users: a registration names its owner.
        foreach ($entries['passkey-challenges-sql'] as ['record' => $record, 'fixture' => $fixture, 'number' => $number]) {
            try {
                seed_passkey_challenge($dbForPlatform, $databaseFactory, $authorization, $databases, $record);
            } catch (\Throwable $error) {
                throw new SeedFailure("{$fixture} record {$number}: " . $error->getMessage(), 0, $error);
            }
        }
        // Messaging follows users: subscribers resolve their targets.
        seed_messaging($dbForPlatform, $databaseFactory, $authorization, $databases, $entries['messaging-sql']);

        // Storage in dependency order whatever the fixture order: every bucket,
        // then every file, then every file token.
        $storage = ['bucket' => [], 'file' => [], 'file_token' => []];
        foreach ($entries['storage-sql'] as $entry) {
            $kind = $entry['record']['kind'] ?? null;
            if (!\is_string($kind) || !isset($storage[$kind])) {
                throw new SeedFailure("{$entry['fixture']} record {$entry['number']}: unsupported storage kind " . \json_encode($kind));
            }
            $storage[$kind][] = $entry;
        }
        $blobsDir = (string) (\getenv('PARITY_SEED_BLOBS') ?: '');
        if ($storage['file'] !== [] && ($blobsDir === '' || !\is_dir($blobsDir))) {
            throw new SeedFailure('the plan has storage files but PARITY_SEED_BLOBS is not a directory');
        }
        foreach ($storage as $kind => $kindEntries) {
            foreach ($kindEntries as ['record' => $record, 'fixture' => $fixture, 'number' => $number]) {
                try {
                    match ($kind) {
                        'bucket' => seed_bucket($dbForPlatform, $databaseFactory, $authorization, $databases, $record),
                        'file' => seed_file($dbForPlatform, $databaseFactory, $authorization, $databases, $blobsDir, $record),
                        'file_token' => seed_file_token($dbForPlatform, $databaseFactory, $authorization, $databases, $record),
                    };
                } catch (\Throwable $error) {
                    throw new SeedFailure("{$fixture} record {$number}: " . $error->getMessage(), 0, $error);
                }
            }
        }

        // Services follow users and storage: notifications resolve console
        // users, videos their bucket and file.
        seed_services($dbForPlatform, $databaseFactory, $authorization, $databases, \array_merge(
            $entries['alerts-sql'],
            $entries['migrations-sql'],
            $entries['videos-sql'],
            $entries['notifications-sql'],
            $entries['reviews-sql'],
            $entries['vcs-sql'],
        ));
        try {
            seed_usage($dbForPlatform, $authorization, $entries['usage-sql']);
        } catch (SeedFailure $error) {
            throw $error;
        } catch (\Throwable $error) {
            throw new SeedFailure('usage-sql: ' . $error->getMessage(), 0, $error);
        }

        $projectCount = $dbForPlatform->count('projects');
        $keyCount = $dbForPlatform->count('keys');
        echo 'loaded ', \count($entries['projects-sql']), ' project, ',
            \count($entries['teams-sql']), ' team, ',
            \count($entries['users-sql']), ' user, ',
            \count($entries['databases-sql']), ' database, ',
            \count($entries['collections-sql']), ' collection, ',
            \count($entries['records-sql']), ' record, ',
            \count($entries['storage-sql']), ' storage, ',
            \count($entries['compute-sql']), ' compute and ',
            \count($entries['rules-sql']), ' rule fixture record(s); platform now has ',
            "{$projectCount} project(s), {$keyCount} key(s)\n";
    } catch (\Throwable $error) {
        $failure = $error;
    }
});

if ($failure !== null) {
    \fwrite(STDERR, 'seed-reference: ' . $failure->getMessage() . "\n");
    \fwrite(STDERR, 'seed-reference: ' . $failure::class . ' at '
        . \basename($failure->getFile()) . ':' . $failure->getLine() . "\n");
    exit(1);
}