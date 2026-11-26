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
 * Only the `projects-sql` importer is supported. A plan that names any other
 * importer is rejected before a document is written, so the adapter cannot
 * silently load a subset of the shared plan.
 */

declare(strict_types=1);

require_once '/usr/src/code/app/init.php';

use Appwrite\Database\Provisioner;
use Swoole\Runtime;
use Utopia\Audit\Adapter\Database as AdapterDatabase;
use Utopia\Audit\Audit;
use Utopia\Config\Config;
use Utopia\Database\Collection;
use Utopia\Database\Database;
use Utopia\Database\DateTime;
use Utopia\Database\Document;
use Utopia\Database\Id;
use Utopia\Database\Permission as DbPermission;
use Utopia\Database\Query;
use Utopia\Database\Role;
use Utopia\Database\Validator\Authorization;

use function Swoole\Coroutine\run;

Runtime::enableCoroutine(SWOOLE_HOOK_ALL);

final class SeedFailure extends RuntimeException
{
}

/**
 * @return array{record: array<string, mixed>, number: int}
 */
function decode_record(string $line, int $number): array
{
    try {
        $record = \json_decode($line, true, 512, JSON_THROW_ON_ERROR);
    } catch (JsonException $error) {
        throw new SeedFailure("record {$number}: invalid JSON: {$error->getMessage()}");
    }

    if (!\is_array($record) || \array_is_list($record)) {
        throw new SeedFailure("record {$number}: expected a JSON object");
    }

    $id = $record['$id'] ?? $record['team']['$id'] ?? $record['user']['$id'] ?? null;
    if (!\is_string($id) || $id === '') {
        throw new SeedFailure("record {$number}: missing \$id");
    }

    return ['record' => $record, 'number' => $number];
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
        'passwordUpdate' => \is_string($user['passwordUpdate'] ?? null) && $user['passwordUpdate'] !== ''
            ? $user['passwordUpdate']
            : DateTime::now(),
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
        if (\array_key_exists('secret', $membership)) {
            $child['secret'] = open_legacy($membership['secret']);
        }
        $authorization->skip(fn () => $db->createDocument('memberships', document_fields($db, $group, 'memberships', $child)));
    }

    foreach (\is_array($user['sessions'] ?? null) ? $user['sessions'] : [] as $session) {
        if (!\is_array($session) || !\is_string($session['$id'] ?? null)) {
            throw new SeedFailure("{$projectId}/{$id}: invalid session");
        }
        $child = \array_merge($internal, $session, [
            '$id' => $session['$id'],
            'secret' => open_legacy($session['secret'] ?? ''),
        ]);
        $authorization->skip(fn () => $db->createDocument('sessions', document_fields($db, $group, 'sessions', $child)));
    }

    foreach (\is_array($user['tokens'] ?? null) ? $user['tokens'] : [] as $token) {
        if (!\is_array($token) || !\is_string($token['$id'] ?? null)) {
            throw new SeedFailure("{$projectId}/{$id}: invalid token");
        }
        $child = \array_merge($internal, $token, [
            '$id' => $token['$id'],
            'secret' => open_legacy($token['secret'] ?? ''),
        ]);
        $authorization->skip(fn () => $db->createDocument('tokens', document_fields($db, $group, 'tokens', $child)));
    }

    foreach (\is_array($user['identities'] ?? null) ? $user['identities'] : [] as $identity) {
        if (!\is_array($identity) || !\is_string($identity['$id'] ?? null)) {
            throw new SeedFailure("{$projectId}/{$id}: invalid identity");
        }
        $child = \array_merge($internal, decode_secrets($identity), ['$id' => $identity['$id']]);
        $authorization->skip(fn () => $db->createDocument('identities', document_fields($db, $group, 'identities', $child)));
    }

    foreach (\is_array($user['targets'] ?? null) ? $user['targets'] : [] as $target) {
        if (!\is_array($target) || !\is_string($target['$id'] ?? null)) {
            throw new SeedFailure("{$projectId}/{$id}: invalid target");
        }
        $child = \array_merge($internal, $target, ['$id' => $target['$id']]);
        $authorization->skip(fn () => $db->createDocument('targets', document_fields($db, $group, 'targets', $child)));
    }

    foreach (\is_array($user['authenticators'] ?? null) ? $user['authenticators'] : [] as $authenticator) {
        if (!\is_array($authenticator) || !\is_string($authenticator['$id'] ?? null)) {
            throw new SeedFailure("{$projectId}/{$id}: invalid authenticator");
        }
        $child = \array_merge($internal, $authenticator, ['$id' => $authenticator['$id']]);
        $authorization->skip(fn () => $db->createDocument('authenticators', document_fields($db, $group, 'authenticators', $child)));
    }

    foreach (\is_array($user['challenges'] ?? null) ? $user['challenges'] : [] as $challenge) {
        if (!\is_array($challenge) || !\is_string($challenge['$id'] ?? null)) {
            throw new SeedFailure("{$projectId}/{$id}: invalid challenge");
        }
        $child = \array_merge($internal, $challenge, ['$id' => $challenge['$id']]);
        $authorization->skip(fn () => $db->createDocument('challenges', document_fields($db, $group, 'challenges', $child)));
    }

    purge($db, $authorization, 'users', $id);
    echo "user {$projectId}/{$id}: loaded\n";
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

        $entries = ['projects-sql' => [], 'teams-sql' => [], 'users-sql' => []];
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
                $entries[$importer][] = decode_record($fixtureLine, $recordNumber);
            }
            echo "plan: {$importer}:{$fixture}\n";
        }
        if ($entries['projects-sql'] === []) {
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
        foreach ($entries['teams-sql'] as ['record' => $record]) {
            seed_team($dbForPlatform, $databaseFactory, $authorization, $databases, $record);
        }
        foreach ($entries['users-sql'] as ['record' => $record]) {
            seed_user($dbForPlatform, $databaseFactory, $authorization, $databases, $teams, $record);
        }

        $projectCount = $dbForPlatform->count('projects');
        $keyCount = $dbForPlatform->count('keys');
        echo 'loaded ', \count($entries['projects-sql']), ' project, ',
            \count($entries['teams-sql']), ' team and ',
            \count($entries['users-sql']), ' user record(s); platform now has ',
            "{$projectCount} project(s), {$keyCount} key(s)\n";
    } catch (\Throwable $error) {
        $failure = $error;
    }
});

if ($failure !== null) {
    \fwrite(STDERR, 'seed-reference: ' . $failure->getMessage() . "\n");
    exit(1);
}