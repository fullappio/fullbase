<?php

/**
 * Installs the A/B campaign's deployment artifacts into the frozen Appwrite
 * reference, after `seed-reference.php` has written the deployment documents.
 *
 * Runs inside the `appwrite` container, bootstrapped like `seed-reference.php`.
 * `run-ab-parity.sh` stages the inputs and calls it once per partition, after
 * the partition's fresh reference has booted (see `ab-programs.json`).
 *
 * Inputs (environment):
 *   PARITY_INSTALL_SPEC   JSON array of install items (required)
 *   PARITY_INSTALL_STAGE  directory holding each item's staged input (required)
 *
 * An item is one of:
 *
 *   {"mode": "build", "project", "kind": "function"|"site", "resource",
 *    "deployment", "input": "<dir under the stage>"}
 *       A real build. The directory is packed, stored as the deployment's
 *       source and submitted to the jobs-service exactly as the builds worker
 *       does for a checked-out tree (`Deployments::createFromDirectory()`, the
 *       path every reference build flow shares). The orchestrator runs the
 *       runtime's own `build.sh`; the jobs worker applies its callbacks and
 *       marks the deployment ready. Nothing about the build is simulated.
 *
 *       With `"framework": "<key>"` (sites only), the deployment is built
 *       with that framework's adapter defaults from app/config/frameworks.php
 *       for the seeded adapter: `buildCommands` is `installCommand &&
 *       buildCommand` and `buildOutput` the `outputDirectory`, which is what
 *       Sites/Http/Deployments/Create.php stores for an upload that sends the
 *       defaults the Console offers. The site must carry that framework. The
 *       restore below puts both fields back to their seeded value.
 *
 *   {"mode": "archive", "project", "kind", "resource", "deployment",
 *    "type": "source"|"output", "input": "<file under the stage>",
 *    "name": "<original file name>"}
 *       A historical archive. A source archive is written to the resource's
 *       device at `Deployments::sourcePath()`, an output archive to the builds
 *       device at `<deployment>/<original name>`, which are the paths
 *       `Deployments/Download/Get.php` reads (`sourcePath` on the functions or
 *       sites device, `buildPath` on the builds device, named after its
 *       basename), and the deployment document points at it.
 *
 * Once every build has finished, every document a build touched (the
 * deployment, the other deployments of its resource, the resource and a
 * function's schedule) is put back to its seeded value, except the
 * deployment's `buildPath`, which now names the real artifact: the seeded
 * metadata (status, sizes, dates, logs, adapter) stays what the fixture says,
 * on both sides of the campaign, and only the artifact is new. A failed build
 * prints its build logs and the loader exits 2; every other failure exits 1.
 */

declare(strict_types=1);

require_once '/usr/src/code/app/init.php';

use Appwrite\Deployment\Deployments;
use Appwrite\Event\Event;
use Appwrite\Event\Publisher\Build as BuildPublisher;
use Swoole\Runtime;
use Utopia\Config\Config;
use Utopia\Database\Database;
use Utopia\Database\Document;
use Utopia\Database\Query;
use Utopia\Database\Validator\Authorization;
use Utopia\Psr7\Stream;
use Utopia\Queue\Broker\Pool as BrokerPool;
use Utopia\Queue\Queue;
use Utopia\System\System;

use function Swoole\Coroutine\run;

Runtime::enableCoroutine(SWOOLE_HOOK_ALL);

final class InstallFailure extends RuntimeException
{
}

const INSTALL_BUILD_TIMEOUT = 600;
const INSTALL_SETTLE_SECONDS = 5;
const INSTALL_STABLE_CHECKS = 3;
const INSTALL_SETTLE_ROUNDS = 24;

/**
 * Attributes of a document that a restore writes back: every stored attribute
 * except the internal and permission keys, which never change through a build.
 *
 * @return array<string, mixed>
 */
function restorable(Document $document): array
{
    $fields = [];
    foreach ($document->getArrayCopy() as $key => $value) {
        if (\in_array($key, ['$id', '$sequence', '$collection', '$tenant', '$permissions', '$createdAt'], true)) {
            continue;
        }
        $fields[$key] = $value;
    }

    return $fields;
}

/**
 * The fields of $current that differ from $wanted, set to the wanted value.
 *
 * @param array<string, mixed> $wanted
 * @return array<string, mixed>
 */
function drift(array $wanted, Document $current): array
{
    $changes = [];
    foreach (restorable($current) as $key => $value) {
        $expected = $wanted[$key] ?? null;
        if ($value != $expected) {
            $changes[$key] = $expected;
        }
    }
    foreach ($wanted as $key => $value) {
        if (!$current->offsetExists($key) && $value !== null) {
            $changes[$key] = $value;
        }
    }

    return $changes;
}

function install_item_context(array $item): string
{
    return "{$item['project']}/{$item['kind']}s/{$item['resource']}/deployments/{$item['deployment']}";
}

$failure = null;
$failedBuilds = 0;

run(function () use (&$failure, &$failedBuilds): void {
    try {
        $specPath = (string) (\getenv('PARITY_INSTALL_SPEC') ?: '');
        $stage = (string) (\getenv('PARITY_INSTALL_STAGE') ?: '');
        if ($specPath === '' || !\is_file($specPath)) {
            throw new InstallFailure('PARITY_INSTALL_SPEC is not a file');
        }
        if ($stage === '' || !\is_dir($stage)) {
            throw new InstallFailure('PARITY_INSTALL_STAGE is not a directory');
        }
        $items = \json_decode((string) \file_get_contents($specPath), true, flags: JSON_THROW_ON_ERROR);
        if (!\is_array($items) || !\array_is_list($items)) {
            throw new InstallFailure('the install spec must be a JSON array');
        }

        global $register, $container;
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

        // The same collaborators the HTTP layer hands Deployments
        // (app/init/resources.php: jobs, platform, publisherForBuilds).
        $jobs = $container->get('jobs');
        $platform = Config::getParam('platform', []);
        $publisherForBuilds = new BuildPublisher(
            new BrokerPool(publisher: $pools->get('publisher')),
            new Queue(System::getEnv('_APP_BUILDS_QUEUE_NAME', Event::BUILDS_QUEUE_NAME)),
        );

        $projects = [];
        $databases = [];
        $pending = [];
        // Seeded state of every document a build may touch, keyed by
        // "<database>|<collection>|<id>"; captured before the first submit.
        $seeded = [];
        $buildPaths = [];

        $remember = function (string $scope, Database $db, string $collection, Document $document) use (&$seeded): void {
            $key = "{$scope}|{$collection}|{$document->getId()}";
            if (!isset($seeded[$key])) {
                $seeded[$key] = ['db' => $db, 'collection' => $collection, 'id' => $document->getId(), 'fields' => restorable($document)];
            }
        };

        foreach ($items as $index => $item) {
            if (!\is_array($item)) {
                throw new InstallFailure("install item {$index} must be an object");
            }
            foreach (['mode', 'project', 'kind', 'resource', 'deployment', 'input'] as $field) {
                if (!\is_string($item[$field] ?? null) || $item[$field] === '') {
                    throw new InstallFailure("install item {$index}: {$field} is required");
                }
            }
            $context = install_item_context($item);
            $collection = match ($item['kind']) {
                'function' => 'functions',
                'site' => 'sites',
                default => throw new InstallFailure("{$context}: unknown kind {$item['kind']}"),
            };
            $input = \realpath($stage . '/' . $item['input']);
            if ($input === false || !\str_starts_with($input, \rtrim((string) \realpath($stage), '/') . '/')) {
                throw new InstallFailure("{$context}: input {$item['input']} is not inside the stage");
            }

            $projectId = $item['project'];
            if (!isset($projects[$projectId])) {
                $project = $authorization->skip(fn () => $dbForPlatform->getDocument('projects', $projectId));
                if ($project->isEmpty()) {
                    throw new InstallFailure("{$context}: project is not seeded");
                }
                $projects[$projectId] = $project;
                $databases[$projectId] = $databaseFactory->project($project);
                $databases[$projectId]->setPreserveDates(true);
            }
            $project = $projects[$projectId];
            $dbForProject = $databases[$projectId];

            $resource = $authorization->skip(fn () => $dbForProject->getDocument($collection, $item['resource']));
            $deployment = $authorization->skip(fn () => $dbForProject->getDocument('deployments', $item['deployment']));
            if ($resource->isEmpty() || $deployment->isEmpty()) {
                throw new InstallFailure("{$context}: the resource or the deployment is not seeded");
            }
            if ($deployment->getAttribute('resourceId') !== $resource->getId()
                || (string) $deployment->getAttribute('resourceInternalId') !== (string) $resource->getSequence()) {
                throw new InstallFailure("{$context}: the deployment does not belong to the resource");
            }

            $remember($projectId, $dbForProject, $collection, $resource);
            $siblings = $authorization->skip(fn () => $dbForProject->find('deployments', [
                Query::equal('resourceId', [$resource->getId()]),
                Query::equal('resourceInternalId', [(string) $resource->getSequence()]),
                Query::limit(100),
            ]));
            foreach ($siblings as $sibling) {
                $remember($projectId, $dbForProject, 'deployments', $sibling);
            }
            $remember($projectId, $dbForProject, 'deployments', $deployment);
            $scheduleId = (string) $resource->getAttribute('scheduleId', '');
            if ($collection === 'functions' && $scheduleId !== '') {
                $schedule = $authorization->skip(fn () => $dbForPlatform->getDocument('schedules', $scheduleId));
                if (!$schedule->isEmpty()) {
                    $remember('console', $dbForPlatform, 'schedules', $schedule);
                }
            }

            if ($item['mode'] === 'archive') {
                $type = $item['type'] ?? '';
                $name = $item['name'] ?? '';
                if (!\in_array($type, ['source', 'output'], true) || !\is_string($name) || $name === '' || \basename($name) !== $name) {
                    throw new InstallFailure("{$context}: an archive needs type source|output and a plain file name");
                }
                if ($type === 'source') {
                    $device = getDevice(($collection === 'sites' ? APP_STORAGE_SITES : APP_STORAGE_FUNCTIONS) . "/app-{$projectId}");
                    $path = Deployments::sourcePath($projectId, $collection, $item['deployment']);
                } else {
                    $device = getDevice(APP_STORAGE_BUILDS . "/app-{$projectId}");
                    $path = $device->getPath("{$item['deployment']}/{$name}");
                }
                $file = \fopen($input, 'rb');
                if ($file === false) {
                    throw new InstallFailure("{$context}: cannot read {$item['input']}");
                }
                try {
                    if (!$device->write($path, Stream::fromResource($file), 'application/gzip')) {
                        throw new InstallFailure("{$context}: cannot write {$path}");
                    }
                } finally {
                    \fclose($file);
                }
                if ($device->getFileSize($path) !== \filesize($input) || \hash_file('sha256', $path) !== \hash_file('sha256', $input)) {
                    throw new InstallFailure("{$context}: {$path} does not read back with the staged size and SHA-256");
                }
                $attribute = $type === 'source' ? 'sourcePath' : 'buildPath';
                $authorization->skip(fn () => $dbForProject->updateDocument('deployments', $item['deployment'], new Document([
                    $attribute => $path,
                    '$updatedAt' => $deployment->getUpdatedAt(),
                ])));
                $dbForProject->purgeCachedDocument('deployments', $item['deployment']);
                $key = "{$projectId}|deployments|{$item['deployment']}";
                $seeded[$key]['fields'][$attribute] = $path;
                echo "install {$context}: {$type} archive {$name} at {$path} (", \filesize($input), " bytes)\n";
                continue;
            }

            if ($item['mode'] !== 'build') {
                throw new InstallFailure("{$context}: unknown mode {$item['mode']}");
            }
            if (!\is_dir($input)) {
                throw new InstallFailure("{$context}: a build input must be a directory");
            }
            if ($collection === 'functions' && $deployment->getAttribute('entrypoint', '') === '') {
                throw new InstallFailure("{$context}: the seeded deployment has no entrypoint to build and run");
            }
            $runtime = $collection === 'functions' ? $resource->getAttribute('runtime', '') : $resource->getAttribute('buildRuntime', '');
            if ($runtime === '') {
                throw new InstallFailure("{$context}: the seeded resource has no runtime to build with");
            }

            $framework = $item['framework'] ?? null;
            if ($framework !== null) {
                $adapter = (string) ($deployment->getAttribute('adapter', '') ?: $resource->getAttribute('adapter', ''));
                $defaults = Config::getParam('frameworks', [])[$framework]['adapters'][$adapter] ?? null;
                if ($collection !== 'sites' || !\is_string($framework) || $resource->getAttribute('framework', '') !== $framework || !\is_array($defaults)) {
                    throw new InstallFailure("{$context}: framework {$framework} with adapter {$adapter} does not match the seeded site");
                }
                $deployment->setAttributes([
                    'buildCommands' => \implode(' && ', \array_filter([$defaults['installCommand'] ?? '', $defaults['buildCommand'] ?? ''])),
                    'buildOutput' => $defaults['outputDirectory'] ?? '',
                ]);
                echo "install {$context}: {$framework} {$adapter} defaults (", $deployment->getAttribute('buildCommands'), ", output ", $deployment->getAttribute('buildOutput'), ")\n";
            }

            $service = new Deployments($jobs, $dbForProject, $project, $platform, $publisherForBuilds);
            $submitted = $service->createFromDirectory($resource, $deployment, INSTALL_BUILD_TIMEOUT, $input);
            $pending[] = ['item' => $item, 'context' => $context, 'db' => $dbForProject, 'collection' => $collection];
            echo "install {$context}: build submitted (status {$submitted->getAttribute('status')}, runtime {$runtime})\n";
        }

        // Wait for every submitted build to reach a terminal state.
        $deadline = \time() + INSTALL_BUILD_TIMEOUT;
        foreach ($pending as ['item' => $item, 'context' => $context, 'db' => $dbForProject]) {
            while (true) {
                $dbForProject->purgeCachedDocument('deployments', $item['deployment']);
                $built = $authorization->skip(fn () => $dbForProject->getDocument('deployments', $item['deployment']));
                $status = $built->getAttribute('status', '');
                if ($status === 'ready') {
                    $buildPaths["{$item['project']}|deployments|{$item['deployment']}"] = $built->getAttribute('buildPath', '');
                    echo "install {$context}: build ready ({$built->getAttribute('buildSize', 0)} bytes at {$built->getAttribute('buildPath', '')})\n";
                    break;
                }
                if (\in_array($status, ['failed', 'canceled'], true) || \time() > $deadline) {
                    $failedBuilds++;
                    \fwrite(STDERR, "install {$context}: build {$status}" . (\time() > $deadline ? ' (timed out)' : '') . "; build logs follow\n");
                    \fwrite(STDERR, (string) $built->getAttribute('buildLogs', '') . "\n");
                    break;
                }
                \sleep(1);
            }
        }

        // Put every touched document back to its seeded value, keeping only
        // the real artifact path. Builds keep working after `ready` (latest
        // deployment, schedule, site screenshots), so the restore repeats
        // until the documents stay unchanged for a few checks in a row.
        $stable = 0;
        for ($round = 0; $round < INSTALL_SETTLE_ROUNDS && $stable < INSTALL_STABLE_CHECKS; $round++) {
            \sleep(INSTALL_SETTLE_SECONDS);
            $changed = 0;
            foreach ($seeded as $key => ['db' => $db, 'collection' => $collection, 'id' => $id, 'fields' => $fields]) {
                if (isset($buildPaths[$key]) && $buildPaths[$key] !== '') {
                    $fields['buildPath'] = $buildPaths[$key];
                }
                $db->purgeCachedDocument($collection, $id);
                $current = $authorization->skip(fn () => $db->getDocument($collection, $id));
                if ($current->isEmpty()) {
                    throw new InstallFailure("{$key}: disappeared during the install");
                }
                $changes = drift($fields, $current);
                if ($changes === []) {
                    continue;
                }
                $changed++;
                $changes['$updatedAt'] = $fields['$updatedAt'] ?? $current->getUpdatedAt();
                $authorization->skip(fn () => $db->updateDocument($collection, $id, new Document($changes)));
                $db->purgeCachedDocument($collection, $id);
                echo "restore {$key}: ", \implode(', ', \array_keys($changes)), "\n";
            }
            $stable = $changed === 0 ? $stable + 1 : 0;
        }
        if ($stable < INSTALL_STABLE_CHECKS) {
            throw new InstallFailure('the built documents kept changing; the seeded metadata could not be restored');
        }

        // The running functions scheduler reads changed schedules by
        // `resourceUpdatedAt >= its last sync` every few seconds and rereads
        // every schedule only every five minutes (src/Appwrite/Schedule/Source/
        // Database.php, packages/schedule Scheduler `syncSeconds`/`snapshotSeconds`).
        // Restoring the seeded stamp can hide the activation the build made, so
        // a schedule an install touched is stamped once more, now. No manifest
        // reads the console schedules collection.
        foreach ($seeded as $key => ['db' => $db, 'collection' => $collection, 'id' => $id]) {
            if ($collection !== 'schedules') {
                continue;
            }
            $authorization->skip(fn () => $db->updateDocument($collection, $id, new Document([
                'resourceUpdatedAt' => \Utopia\Database\DateTime::now(),
            ])));
            $db->purgeCachedDocument($collection, $id);
            echo "resync {$key}: resourceUpdatedAt\n";
        }

        // A site build is followed by a screenshot, which runs the site and
        // leaves its runtime warm with the environment of the build-time
        // documents (OPEN_RUNTIMES_STATIC_FALLBACK from the detected
        // fallbackFile, for one). The executor keeps a warm runtime's
        // variables, so stop every runtime of an installed deployment through
        // the executor's own API: the first request then starts it from the
        // restored documents, as on a freshly booted reference.
        $executor = new \Executor\Executor();
        foreach ($pending as ['item' => $item, 'context' => $context]) {
            try {
                $executor->deleteRuntime($item['project'], $item['deployment']);
                echo "runtime {$context}: stopped\n";
            } catch (\Throwable $error) {
                echo "runtime {$context}: none running (", $error->getMessage(), ")\n";
            }
        }

        echo 'installed ', \count($items), ' item(s): ', \count($pending), ' build(s), ', $failedBuilds, " failed\n";
    } catch (\Throwable $error) {
        $failure = $error;
    }
});

if ($failure !== null) {
    \fwrite(STDERR, 'install-reference: ' . $failure->getMessage() . "\n");
    \fwrite(STDERR, 'install-reference: ' . $failure::class . ' at '
        . \basename($failure->getFile()) . ':' . $failure->getLine() . "\n");
    exit(1);
}
exit($failedBuilds > 0 ? 2 : 0);
