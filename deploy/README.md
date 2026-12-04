# Continuous deployment

Every push to `dev` or `main` on `fullappio/fullbase` deploys automatically:

| Branch | Environment | Account | API (`fullbase`) | Console (`fullbase-admin`) |
|---|---|---|---|---|
| `dev` | development | Mabza | `api.mabza.dev` | `admin.mabza.dev` |
| `main` | production | Vocostar | `fullbase-api.vocostar.com` | `fullbase-admin.vocostar.com` |
| `main` | production | FullApp | `api.fullapp.dev` | `admin.fullapp.dev` |

Work lands on `dev` first; merging `dev` into `main` deploys production.
Each environment's public settings are in [`environments/`](environments/). Account IDs and
D1 database IDs are not stored anywhere in the repository.

## How it runs

The deployer is [`watch.sh`](watch.sh), a systemd user timer on **mabzawork** installed by
[`install-watcher.sh`](install-watcher.sh). Every two minutes it fetches `dev` and `main`;
when a head moved, it checks that commit out in its own clone
(`~/.local/share/fullbase-deploy/repo`), then:

1. builds the API once (`build-api.sh`: Rust 1.99.1, worker-build 0.8.7, pinned Wrangler);
2. for each environment of the branch: `deploy-api.sh` renders
   [`wrangler.api.toml.in`](wrangler.api.toml.in) with the account's `fullbase-platform` D1
   database (looked up by name), applies pending D1 migrations, deploys and checks
   `/v1/health/version`; then `build-admin.sh` and `deploy-admin.sh` build the Console against
   that environment's API and deploy it;
3. posts the result on the commit as the `fullbase/deploy` status (pending, success, failure).

Only commits pushed to `dev` and `main` deploy: pull requests and forks never reach the
machine. A failed commit is not retried; push a fix. The scripts refuse to deploy an
environment from another branch (`dev` can never reach production).

Cloudflare access is this machine's Wrangler login; each environment's account ID lives in
`~/.config/fullbase/<env>/wrangler.production.toml`. The same `build-*.sh` and `deploy-*.sh`
scripts also run unchanged under Cloudflare Workers Builds, if the repository is later
connected there (root `/` or `apps/console`, build variable `FULLBASE_ENV`).

## Which version is deployed

- On GitHub: the `fullbase/deploy` status on each commit of `dev` and `main`.
- On Cloudflare: every deployment is tagged `<branch>-<commit12>` with the message
  `fullbase <branch> <commit>` (**Workers & Pages → fullbase → Deployments**, or
  `npx wrangler deployments list --name fullbase`).
- On mabzawork: `~/.local/share/fullbase-deploy/state/<branch>.deployed` and the logs in
  `~/.local/share/fullbase-deploy/logs/`.

## Operating the watcher

```sh
deploy/install-watcher.sh                       # install or update the timer
systemctl --user list-timers fullbase-deploy.timer
journalctl --user -u fullbase-deploy.service -n 50
systemctl --user start fullbase-deploy.service  # check now instead of waiting
rm ~/.local/share/fullbase-deploy/state/main.failed   # retry a failed main commit
```

## Runtime secrets

`_APP_OPENSSL_KEY_V1`, `_APP_DOMAIN`, `_APP_CONSOLE_DOMAIN`, `_APP_CONSOLE_URL` and
`_APP_CONSOLE_HOSTNAMES` are set once per account and kept by every later deployment
(copies in `~/.config/fullbase/<env>/secrets.json`). Never rotate `_APP_OPENSSL_KEY_V1`
without re-encrypting the data.

## Limits

An API build compiles the whole Rust Worker with full LTO: about six minutes from a cold
cache, less once `~/.local/share/fullbase-deploy/target` is warm. A `main` push deploys the
two production environments one after the other.
