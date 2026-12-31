# Thock Plus backend

The service behind the hosted Thock Agent (spec: `thock/specs/v25-thock-plus-hosted-agent.md`,
Stage 1) and vault sync between the desk and the phone (`thock/specs/v34-vault-sync.md`, wire
contract `thock/specs/v34-vault-sync-api.md`). It owns users, entitlements, and a usage ledger in
Postgres; plans are rows you edit, not code; billing is absent by design (Polar arrives in Stage 2
as a driver that grants into this store). For sync it stores encrypted snapshots it cannot read and
queues the phone's writes until the desk applies them.

- `main.go`: the HTTP API and the allowance loop.
- `store.go`: the Postgres store (settings, plans, invites, users, ledger) over `pgx`.
- `db.go`: the connection pool and the migration runner.
- `migrations/`: numbered SQL files, embedded in the binary and applied once each at startup.
- `plans.go`: the plan shape and its validation.
- `gateway.go`: the OpenRouter provisioning-key driver and the fake used without a key.
- `agent_credentials.go`: credentials that open the Thock Agent only: routes, keys and storage.
- `vault.go`: the sync routes, the device-or-user auth, path validation, the sweeper.
- `vault_store.go`: vaults, devices, files, writes and pairings; versions and seqs under a row lock.
- `blobs.go`: the blob store interface and the local store that serves signed URLs itself.
- `feed.go`: the server-sent-events hub, the push interface with its logging fake, push spacing.
- `apns.go`: the APNs client (HTTP/2, ES256 provider token) that sends the silent push.

No Dockerfile: Cloud Run buildpacks build it from source.

## Storage

`DATABASE_URL` is a `postgres://` URL. Startup connects, takes an advisory lock, applies every
migration in `migrations/` that `schema_migrations` doesn't list yet (each in its own
transaction), and only then serves traffic. `go run . migrate` does the same and exits, for
running a migration ahead of a deploy. Add a migration by adding `migrations/000N_<what>.sql`;
never edit an applied file. A new table must `enable row level security` in the migration that
creates it, or Supabase's REST API serves it to anyone with the anon key
(`TestEveryTableHasRowLevelSecurity` fails until it does).

The pool runs pgx in exec mode, which needs no server-side prepared statements, so a
transaction-mode pooler (Supabase's port 6543) works as the URL. The gateway key secrets live
in the `users` and `agent_credentials` tables: extractable by design (spec decision 12), bounded by their spend caps.

## How the allowance works

Each user gets one OpenRouter provisioned key capped at the plan's allowance in dollars, so the
gateway itself is the hard stop even if this service is down. On every entitlement read the
service pulls the key's cumulative spend (at most every 30 seconds), converts it to normalized
units (`units_per_dollar` in `settings`, 100 by default, so a unit is a cent), and:

- disables the key when the balance reaches zero (and re-enables it after a top-up),
- raises the key's cap when the allowance grows (top-up, plan change, new cycle),
- starts a fresh cycle from the current spend once `cycle_days` have passed.

The app polls `GET /v1/entitlement` after every agent turn; that is what the panel footer shows.
The sync-and-enforce step is serialized in the process, so run one instance.

The phone has a key of its own (`thock/specs/v35-phone-ask.md` §5.1), minted on its first
`GET /v1/vault/agent` and stored beside the desk key in the `phone_gateway_*` columns. The
allowance stays one pool: used units are the spend on both keys, each above its own cycle
baseline, so a turn on the phone moves the bar the desk shows. Exhaustion disables both keys, a
top-up or a new cycle re-enables both, and a rollover or admin reset moves both baselines. Each
key's cap is its own baseline plus the allowance, so with this service down and both keys abused
the worst case is twice the allowance. The phone key is revoked whenever the phone goes
(*Disconnect phone*, a second pairing, vault delete or reset), when the vault lapses, and when the
user is revoked; the next grant mints a fresh one. A user whose phone never asked has no phone
key and costs no extra gateway calls.

An agent credential (`tpa_…`, `thock/specs/v65-vault-owner.md` §7.8) lets another computer of the
account use the Thock Agent. Each has a key of its own in `agent_credentials`, minted on its first
`GET /v1/entitlement`, and that key joins the pool like the phone's: its spend counts, and it goes
off and on with the others. An account holds at most 16, so the worst case above grows by one
allowance per credential in use. Ending one deletes its key and keeps what it spent in the pool;
when the gateway fails, the credential is dead anyway and the row stays listed for a retry. An agent
key that is missing at the gateway is logged and counts as unspent this cycle; the account's other keys carry on.
Revoking the user deletes every key. These credentials are looked up only by `resolveAgent`, never
by the lookups the other routes share.

## API

Errors are `{"error": "<a sentence the app shows as is>", "code": "<what the app branches on>"}`.
The sync routes' codes are listed in the contract (§3.3); the older routes carry a code derived from
the status (`unauthorized`, `revoked`, `not_found`, …).

| Method | Path | Auth | Purpose |
|---|---|---|---|
| POST | `/v1/connect` | none | `{"invite_code", "device"}` → `{"credential", "entitlement"}` |
| GET | `/v1/entitlement` | `Bearer <credential>` or `Bearer <agent credential>` | plan, balance, model tiers, the caller's own gateway key |
| POST | `/v1/disconnect` | `Bearer <credential>` | revoke every key (desk, phone, agent credentials) and the credential |
| POST | `/v1/credential/rotate` | `Bearer <credential>` | `{"new_credential_hash"}` → 204; the old credential is dead, everything else stays |
| POST | `/v1/agent-credentials` | `Bearer <credential>` | `{"name"}` → `{"id", "name", "created_at", "last_used_at", "credential"}`, the credential this once |
| GET | `/v1/agent-credentials` | `Bearer <credential>` | list them (no secrets) |
| DELETE | `/v1/agent-credentials/{id}` | `Bearer <credential>` | end one and its key |
| DELETE | `/v1/agent-credentials/me` | `Bearer <agent credential>` | end itself and its key |
| GET | `/v1/vault/agent` | `Bearer <phone credential>` | the phone's grant: balance, model tiers, gateway base URL and the phone's own key |
| POST | `/v1/vault/feedback` | `Bearer <phone credential>` | a problem report (`description`, `details`, up to three PNG/JPEG `screenshots` as base64) → an issue on the feedback repository, `{"number"}` back; 5 per phone per hour |
| GET | `/admin/plans` | `Bearer <ADMIN_TOKEN>` | `units_per_dollar` and every plan |
| PUT | `/admin/plans/{id}` | admin | create or replace a plan (body: the plan JSON) |
| PUT | `/admin/settings` | admin | `{"units_per_dollar": N}` |
| POST | `/admin/invites` | admin | `{"plan", "max_uses", "note"}` → invite code |
| GET | `/admin/invites` | admin | list invites |
| GET | `/admin/users` | admin | list users (no secrets) |
| POST | `/admin/users/{id}/allowance` | admin | `{"reset": true}`, `{"adjust_units": N}`, `{"plan": "id"}` |
| POST | `/admin/users/{id}/revoke` | admin | kill every key, lock the credential (also lapses the user's vault) |
| GET | `/admin/users/{id}/ledger` | admin | the user's ledger entries |
| POST | `/admin/users/{id}/vault/lapse` | admin | `{"lapsed": true|false}`: what a billing driver does on cancel and renew |
| GET | `/health` | none | `ok` when the database answers |

`GET /v1/vault/agent` answers `{"status", "allowance_units", "used_units", "remaining_units",
"warn_at_percent", "cycle_ends_at", "gateway": {"provider", "base_url", "api_key", "models"}}`
with `status` `active` or `exhausted`. It runs the allowance loop, so the phone asking before a
turn keeps the balance and the hard stop current while the desk is closed. A desk credential gets
`role_forbidden`, a lapsed vault `plus_lapsed`, and the desk key never appears in it.

The other vault sync routes under `/v1/vault` are specified field by field in
`thock/specs/v34-vault-sync-api.md` §6 and are not repeated here. The desk calls them with its
Plus credential; the phone with the `tpp_…` credential pairing mints. `GET /v1/entitlement` carries
a `vault` object once the user has one, and a plan's `limits.vault_quota_bytes` (0 = no vault) is
what sizes it; the seeded `plus` and `dev` plans get 200 MB.

A plan body looks like this; `name`, `cycle_days` (30), `models.fast` (falls back to
`default`) and `limits.warn_at_percent` (80) are optional:

```json
{
  "name": "Thock Plus",
  "allowance_units": 1000,
  "cycle_days": 30,
  "models": {"default": "google/gemini-2.5-flash", "fast": "google/gemini-2.5-flash-lite"},
  "limits": {"warn_at_percent": 80, "max_turns_per_session": 200}
}
```

The first migration seeds `plus` and `dev` with those numbers. A revoked or unknown credential
answers 403/401; the app then falls back to the free BYO path.

## Tests

```sh
go test ./...
```

The tests run against a real Postgres. By default they start an embedded one (the binary is
downloaded once into the system temp dir, so the first run needs the network); set
`THOCK_PLUS_TEST_DATABASE_URL` to a server whose role may `create database` to use that
instead. Every test gets its own freshly migrated database.

## Local run

```sh
DATABASE_URL=postgres://... ADMIN_TOKEN=dev PORT=8080 go run .
# mint an invite for the seeded dev plan
curl -s -H 'Authorization: Bearer dev' -d '{"plan":"dev","max_uses":5,"note":"me"}' localhost:8080/admin/invites
```

Point the app at it with `THOCK_PLUS_URL=http://localhost:8080` (or `[plus] url` in the user-level
`settings.toml`). Without `OPENROUTER_MANAGEMENT_KEY` the keys are fake and no request reaches a
model, which is enough to exercise connect, balance, exhaustion (via `adjust_units`), and revocation.

## Running the sync server locally

With no bucket configured the service *is* the blob store: `BLOB_STORE=local` (the default) keeps
blobs as files under `BLOB_DIR` and hands out signed URLs that point back at
`PUBLIC_URL/v1/vault/blobs/{token}`. That makes `go run .` a complete sync server for one machine,
which is how the desk and the phone are developed against it.

```sh
DATABASE_URL=postgres://... ADMIN_TOKEN=dev PORT=8080 \
  BLOB_DIR=/tmp/thock-blobs PUBLIC_URL=http://192.168.1.20:8080 go run .
```

| Variable | Meaning |
|---|---|
| `BLOB_STORE` | `local` (default) or `gcs`. With `gcs`, blobs live in the `BLOB_BUCKET` bucket as `<vault id>/<blob id>` and clients get V4 signed URLs straight to the bucket; the process signs with its own account through IAM, so that account needs `roles/storage.objectAdmin` on the bucket and `roles/iam.serviceAccountTokenCreator` on itself (deploy.sh grants both). Locally, `gcloud auth application-default login` is enough. |
| `BLOB_BUCKET` | The Cloud Storage bucket for `BLOB_STORE=gcs`. |
| `BLOB_DIR` | Where the local store keeps blobs; defaults to `thock-plus-blobs` under the system temp dir. |
| `BLOB_SIGNING_KEY` | HMAC key for the local store's URLs. Unset, a random per-process key is used, so URLs die with the process (fine for one machine; set it to survive restarts). |
| `PUBLIC_URL` | The base URL clients reach this process at, used in signed URLs. Defaults to `http://localhost:PORT`; set it to the LAN address when a phone on the same network should download. |

Pairing a test client by hand, with a desk credential from `POST /v1/connect`:

```sh
DESK=tpk_...
# the desk creates the vault (key_check is the first 32 hex of sha256("thock-vault-key-check/1" || key))
curl -s -H "Authorization: Bearer $DESK" -d '{"device_name":"my laptop","key_check":"0123456789abcdef0123456789abcdef"}' localhost:8080/v1/vault
# mint a pairing code and redeem it as the phone
curl -s -X POST -H "Authorization: Bearer $DESK" localhost:8080/v1/vault/pairings
curl -s -d '{"code":"K7MP-4QZX","device_name":"my phone","platform":"ios"}' localhost:8080/v1/vault/pair
# → {"credential":"tpp_...","device":{...},"vault":{...}}
PHONE=tpp_...
curl -s -H "Authorization: Bearer $PHONE" localhost:8080/v1/vault/files
curl -N -H "Authorization: Bearer $PHONE" localhost:8080/v1/vault/feed
```

Uploads are begin (`POST /v1/vault/files/{path}`), `PUT` the envelope to the returned URL, then
`POST /v1/vault/files/{path}/commit`. Without APNs credentials pushes are logged, not sent (see
*Silent push* below). A sweeper runs hourly and prunes lapsed
vaults after 30 days, uploads begun but never committed after an hour, tombstones after 30 days,
acked writes after a week, and spent pairing codes.

The GCS store has a round-trip test against a real bucket that runs only when asked:
`THOCK_GCS_BUCKET=thock-505921-vault-blobs go test -run RealBucket ./...` with application-default
credentials that can read, write and sign.

## Deploy

`deploy.sh` does the whole thing against the `thock-505921` project: it enables the APIs,
stores `DATABASE_URL` and `ADMIN_TOKEN` (and `OPENROUTER_MANAGEMENT_KEY` when given) in Secret
Manager, gives the service's own account access to them, creates the vault blob bucket
(`<project>-vault-blobs`, uniform access, public access prevented) with the account as object
admin and token creator on itself, and deploys from source with `--max-instances 1` and
`BLOB_STORE=gcs`. Migrations run when the new revision starts.

```sh
DATABASE_URL='postgresql://...' ./deploy.sh              # first deploy, minting an admin token
OPENROUTER_MANAGEMENT_KEY='sk-or-...' ./deploy.sh        # add or rotate the gateway key
./deploy.sh                                              # redeploy the code only
```

Read the admin token back with `gcloud secrets versions access latest --secret thock-plus-admin`.

Problem reports from the phone become issues on a private repository (`FEEDBACK_REPO`, by default
`DiegoTavares/thock-feedback`; screenshots are committed there and embedded). The service needs a
fine-grained token for that one repository with *Issues: write* and *Contents: write*:

```sh
FEEDBACK_GITHUB_TOKEN='github_pat_...' ./deploy.sh      # add or rotate the feedback token
```

Without it the route answers `503 feedback_unavailable` and the phone says reporting isn't set up.

## Silent push

When the desk changes the vault, the service sends the phone a silent push (`content-available: 1`,
`apns-push-type: background`, priority 5; payload and spacing in the contract §6.5), and the phone
syncs. The first change after a quiet spell is pushed before the desk's request answers; later ones
are held to one push per ten minutes and go out on a later desk request, because Cloud Run gives the
instance CPU only while it serves one. A phone request clears a held push, and a phone holding the
feed keeps it held. Each push sent is logged as `pushed to the phone of vault …`. The phone hands its token over at pairing
(`apns_token` in `POST /v1/vault/pair`) and whenever iOS gives it a new one
(`PATCH /v1/vault/devices/me` with `{"apns_token": "<hex>"}`, or `null` to stop). APNs answering
410 or `BadDeviceToken` makes the service forget the token until the phone sends another.

| Variable | Meaning |
|---|---|
| `APNS_KEY` | The contents of the `.p8` APNs auth key (Certificates, Identifiers & Profiles → Keys, with Apple Push Notifications service enabled). Unset, pushes are logged, not sent. Secret `apns-auth-key`. |
| `APNS_KEY_ID` | The key's 10-character id. Required with `APNS_KEY`. Secret `apns-key-id`. |
| `APNS_TEAM_ID` | The developer team; defaults to `KY338LSPPB`. |
| `APNS_TOPIC` | The app's bundle id; defaults to `com.thethock.ios`. |
| `APNS_ENVIRONMENT` | `production` (default: TestFlight and App Store builds) or `sandbox` (a build run from Xcode). A token from the other environment is refused as `BadDeviceToken` and forgotten; the phone offers its token once per launch, so it comes back on the next one. |

```sh
APNS_KEY="$(cat AuthKey_ABC123DEFG.p8)" APNS_KEY_ID=ABC123DEFG ./deploy.sh   # add or rotate the APNs key
```

The App ID needs the Push Notifications capability and the app the `aps-environment` entitlement,
or iOS never hands it a token.
