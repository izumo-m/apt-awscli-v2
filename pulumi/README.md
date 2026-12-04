# Pulumi — Lambda Infrastructure Setup

Deploy Lambda + EventBridge infrastructure via Pulumi that automatically keeps the APT repository up to date.

## Architecture

Running `pulumi up` creates the following AWS resources:

| Resource | Description |
|---------|------|
| S3 Bucket | APT repository hosting (public read) |
| S3 BucketObject | `index.html` generated from `README.md` (updated on each deploy) |
| SSM Parameter Store | GPG signing private key (SecureString) |
| Lambda Function | Detects new versions, builds deb packages, updates APT index |
| IAM Roles | Lambda execution role, EventBridge scheduler role |
| EventBridge Scheduler | Periodic Lambda execution (default: Tue–Sat UTC 0:00 = Tue–Sat JST 9:00) |
| CloudWatch Logs | Lambda log retention |
| SNS Topic + CloudWatch Alarm | Lambda failure email notifications (optional) |

## Prerequisites

- Pulumi CLI (see installation instructions below)
- Node.js 18 or later
- Docker (used for Lambda cross-compilation builds)
- [cargo-make](https://github.com/sagiegurari/cargo-make) (`cargo install cargo-make`)
- [cargo-audit](https://github.com/rustsec/rustsec/tree/main/cargo-audit) (`cargo install cargo-audit --locked`; required by `tools/release.sh`)
- AWS credentials (permissions for S3 / SSM / IAM / Lambda / EventBridge operations)

## Required IAM Permissions

Grant the following to the user/role running `pulumi up`.

**AWS Managed Policy**

- `PowerUserAccess`

**Custom Inline Policy (for IAM role operations)**

```json
{
  "Version": "2012-10-17",
  "Statement": [
    {
      "Effect": "Allow",
      "Action": [
        "iam:CreateRole",
        "iam:DeleteRole",
        "iam:GetRole",
        "iam:PutRolePolicy",
        "iam:GetRolePolicy",
        "iam:ListRolePolicies",
        "iam:DeleteRolePolicy",
        "iam:PassRole"
      ],
      "Resource": "*"
    }
  ]
}
```

> **Note:** GPG key existence checks use only `ssm:DescribeParameters`, so `ssm:GetParameter` / `kms:Decrypt` are not required for the deploying user (they are granted to the Lambda execution role instead).

## Installing Pulumi CLI

```bash
curl -fsSL https://get.pulumi.com | sh
```

Verify installation:

```bash
which pulumi
pulumi version
```

Update:

```bash
curl -fsSL https://get.pulumi.com | sh
```

## Initial Setup

### Install Dependencies

```bash
cd pulumi  # this directory
npm ci
```

### Create the S3 Backend Bucket

```bash
npm run bootstrap -- --backend s3://your-apt-pulumi-state

# To configure versioning (number of versions to retain):
# npm run bootstrap -- --backend s3://your-apt-pulumi-state --versioning 5
```

### Log In and Initialize the Stack

```bash
pulumi login s3://your-apt-pulumi-state
pulumi stack init dev
```

### Create Configuration File

Copy from the sample and edit:

```bash
cp Pulumi.sample.yaml Pulumi.dev.yaml
$EDITOR Pulumi.dev.yaml
```

Optionally, add the following to `pulumi/.env` and load with `direnv` or similar (`.env` is already in `.gitignore`):

```bash
export PULUMI_BACKEND_URL=s3://your-apt-pulumi-state  # Can replace `pulumi login`
export PULUMI_CONFIG_PASSPHRASE=                      # No secrets in state; passphrase not needed
export PULUMI_PAGER=                                  # Disable pager
```

### Deploy

```bash
pulumi up
```

Running `pulumi up` automatically executes the following:

1. Generates a GPG key and registers it in SSM Parameter Store (`SecureString`), if not already present
2. Creates an S3 bucket and configures the public read policy
3. Creates IAM roles and policies (for Lambda and the scheduler)
4. Builds the Lambda function (via Docker) and deploys it, capturing a source snapshot for later `preview --diff`
5. Backs up `Pulumi.{stack}.yaml` to the state bucket as a managed `aws.s3.BucketObjectv2`
6. Configures a schedule (default: Tue–Sat UTC 0:00 = Tue–Sat JST 9:00) using EventBridge Scheduler

### Example Pulumi.dev.yaml Configuration

Define the required configuration in `Pulumi.dev.yaml`. This single file contains all configuration.

```yaml
config:
  aptAwscliV2:email: user@example.com
  aptAwscliV2:maintainerName: Your Name
  aptAwscliV2:s3Uri: s3://your-apt-bucket/apt/
```

## Setup on Another Machine

To use an already-deployed environment on a different machine:

```bash
cd pulumi
npm ci

pulumi login s3://your-apt-pulumi-state
pulumi stack select dev

# Restore Pulumi.dev.yaml from Pulumi state
npm run restore-config dev

# Start operations
pulumi preview
pulumi up
```

## Configuration File Synchronization

`Pulumi.{stack}.yaml` is backed up to the Pulumi state bucket as a managed asset
(`aws.s3.BucketObjectv2` at `s3://<state-bucket>/stack-configs/Pulumi.{stack}.yaml`).
Edits to the file appear as a normal diff in `pulumi preview` and are uploaded
during `pulumi up` as part of the stack itself — no post-hook involved.

To pull the latest configuration on another machine, run
`npm run restore-config <stack>` (you will be prompted to confirm overwriting).
If the state bucket has versioning enabled (see `--versioning` on
`npm run bootstrap`), historical versions of the file can be inspected with
`aws s3api list-object-versions` / `get-object --version-id`.

## Deleting Resources

```bash
npm run destroy
```

Deletes all AWS resources (Lambda, S3, IAM, EventBridge, etc.). If `PULUMI_BACKEND_URL` is set to an S3 URL, you are prompted whether to also delete the state bucket.

```
Pulumi stack has been destroyed.
Do you also want to delete the state bucket "s3://your-apt-pulumi-state"? [y/N]
```

- `y` → Empties and deletes the state bucket
- `N` → Keeps the state bucket (can be reused later)

## Deploying in Environments with Restricted IAM Permissions

If only `PowerUserAccess` is granted and IAM role creation is not permitted, have an administrator deploy the IAM resources separately.

### Administrator (Initial setup / when IAM changes are needed)

```bash
npm run up:iam   # Deploy only aws:iam/* resources
```

### Developer (Normal operations)

```bash
pulumi up    # Deploys all resources (skips IAM if unchanged)
```

If there are pending IAM changes, a permission error occurs at the start and execution stops without touching other resources. Ask the administrator to run `npm run up:iam`.

## Client Configuration After Deployment

Given `aptAwscliV2:s3Uri: s3://your-apt-bucket/apt/`, configure the client as follows.
Replace the region in the URL (`ap-northeast-1`) with your `aws:region` value:

```bash
# Import the signing public key
curl -fsSL https://your-apt-bucket.s3.ap-northeast-1.amazonaws.com/apt/public.key \
  | sudo gpg --dearmor -o /usr/share/keyrings/apt-awscli-v2.gpg

# Add APT source
echo "deb [signed-by=/usr/share/keyrings/apt-awscli-v2.gpg] \
  https://your-apt-bucket.s3.ap-northeast-1.amazonaws.com/apt stable main" \
  | sudo tee /etc/apt/sources.list.d/aws-tools.list

# Install
sudo apt update
sudo apt install awscli-v2
sudo apt install session-manager-plugin
```

## Customization

All configuration is managed through config keys in `Pulumi.*.yaml`. Re-run `pulumi up` after making changes.

### Selecting Managed Packages

The default includes both AWS CLI v2 and Session Manager Plugin. To manage AWS CLI v2 only:

```yaml
config:
  aptAwscliV2:aptPackages:
    - aws-cli
```

### Multi-architecture (amd64 + arm64)

```yaml
config:
  aptAwscliV2:aptArches:
    - amd64
    - arm64
```

### Changing the Schedule

Default: `cron(0 0 ? * TUE-SAT *)` — runs at JST 9:00 on Tue–Sat, to pick up AWS releases from the previous US business day.

To change to daily at UTC 0:00:

```yaml
config:
  aptAwscliV2:scheduleCron: "cron(0 0 ? * * *)"
```

**EventBridge cron expression syntax**

Format: `cron(minute hour day month day-of-week year)`

| Field | Value Range | Wildcards |
|-----------|---------|-------------|
| Minute | 0–59 | `, - * /` |
| Hour | 0–23 | `, - * /` |
| Day | 1–31 | `, - * / ? L W` |
| Month | 1–12 or JAN–DEC | `, - * /` |
| Day-of-week | 1–7 or SUN–SAT | `, - * / ? L #` |
| Year | 1970–2199 | `, - * /` |

> **Note:** Either day or day-of-week must always be `?` (unspecified). Specifying values for both will result in an error.

**Main wildcards:**

| Symbol | Meaning | Example |
|------|------|-----|
| `*` | All values | `*` (every hour, every day, etc.) |
| `?` | Unspecified (day and day-of-week only) | `?` in day → specify by day-of-week |
| `-` | Range | `MON-FRI` (Monday through Friday) |
| `,` | List | `WED,THU,FRI` |
| `/` | Interval | `0/6` (every 6 starting from 0) |
| `L` | Last day / last day-of-week | `L` in day (end of month), `6L` in day-of-week (last Friday) |
| `W` | Nearest weekday (day only) | `15W` (nearest weekday to the 15th) |
| `#` | Nth day-of-week (day-of-week only) | `2#1` (first Monday) |

**Configuration examples:**

```yaml
# Every day at UTC 0:00 (default runs Tue–Sat only)
aptAwscliV2:scheduleCron: "cron(0 0 ? * * *)"

# Weekdays only, UTC 9:00 (Japan Standard Time 18:00)
aptAwscliV2:scheduleCron: "cron(0 9 ? * MON-FRI *)"

# Every Monday UTC 3:00
aptAwscliV2:scheduleCron: "cron(0 3 ? * MON *)"

# Every 6 hours (0:00, 6:00, 12:00, 18:00)
aptAwscliV2:scheduleCron: "cron(0 0/6 ? * * *)"

# 1st and 15th of every month at UTC 0:00
aptAwscliV2:scheduleCron: "cron(0 0 1,15 * ? *)"

# Last day of every month at UTC 0:00
aptAwscliV2:scheduleCron: "cron(0 0 L * ? *)"
```

> All times are **UTC**. Since Japan Standard Time (JST) is UTC+9, to run at JST 9:00, specify UTC 0:00 (`cron(0 0 ...)`).

### Setting Maximum Version Retention

```yaml
config:
  aptAwscliV2:maxVersions: "3"
```

### Failure Notifications (SNS Email)

When `notificationEmail` is set, email notifications are sent when the Lambda function fails.

```yaml
config:
  aptAwscliV2:notificationEmail: alert@example.com
```

**Resources created:**

| Resource | Name | Description |
|----------|------|-------------|
| SNS Topic | `{resourcePrefix}-notification` | Notification channel |
| SNS Subscription | (email) | Email subscription to the topic |
| CloudWatch MetricAlarm | `{resourcePrefix}-lambda-errors` | Triggers on Lambda errors |

**Alarm conditions:**

The CloudWatch Alarm monitors the `AWS/Lambda` → `Errors` metric for the Lambda function. It triggers when the sum of errors in a **60-second period** is **≥ 1**. Missing data is treated as "not breaching" (no false alarms when the function is not invoked). This covers crashes, timeouts, and unhandled exceptions.

**Subscription confirmation (Important)**

After the first deployment, a confirmation email is sent to the configured address. Confirm the subscription **via SDK, not by clicking the email link**:

```bash
npm run confirm-subscription -- '<URL from confirmation email>'
```

The confirmation email contains a URL in this format:
```
https://sns.<region>.amazonaws.com/?Action=ConfirmSubscription&TopicArn=arn:aws:sns:...&Token=<token>
```

> **Note:** Do **not** click the "Confirm subscription" link in the email.
> Clicking the link sets `ConfirmationWasAuthenticated=false`, allowing anyone to unsubscribe using the same link format.
> Confirming via SDK sets `ConfirmationWasAuthenticated=true`, requiring AWS authentication (console or CLI) to unsubscribe, which is more secure.

**Verifying notifications:**

```bash
npm run invoke '{"fail_for_test": true}'
```

This intentionally raises an exception in the Lambda function. If everything is configured correctly, you should receive an alarm email within a few minutes.

**Changing the email address:**

Update `notificationEmail` in `Pulumi.{stack}.yaml` and run `pulumi up`. A new confirmation email is sent; repeat the SDK confirmation step above.

**Disabling notifications:**

Remove the `notificationEmail` key from `Pulumi.{stack}.yaml` and run `pulumi up`. The SNS Topic, Subscription, and CloudWatch Alarm are deleted.

### Disabling the Scheduler (Manual Execution Only)

```yaml
config:
  aptAwscliV2:enableScheduler: "false"
```

### Reusing an Existing Bucket

Specify the bucket name and prefix with `s3Uri`.

```yaml
config:
  aptAwscliV2:s3Uri: s3://my-existing-bucket/apt/
```

### Enabling Access Logs

```yaml
config:
  aptAwscliV2:accessLogsS3Uri: s3://my-logs-bucket/access-logs/
  # aptAwscliV2:accessLogRetentionDays: "90"  # Log retention days (-1 for indefinite, default: -1)
```

If `s3Uri` and `accessLogsS3Uri` share the same bucket, **use different prefixes** so that APT files and logs do not intermingle.

```yaml
config:
  aptAwscliV2:s3Uri: s3://my-bucket/apt/
  aptAwscliV2:accessLogsS3Uri: s3://my-bucket/logs/
```

> **Note:** A shared bucket has public access enabled (for the APT repository). If logs must be completely private, use a separate bucket.

## Post-Deployment Verification (Smoke Test)

```bash
# Verify the GPG key was registered in SSM
aws ssm get-parameter --name /your-prefix/private.key --with-decryption

# Invoke Lambda manually
npm run invoke '{}'

# Skip deb build; only regenerate index, sign, and sync to S3
# (useful after updating the signing key or when InRelease needs regeneration)
npm run invoke '{"deploy_only": true}'

# Intentionally raise an exception (for verifying notification behavior)
npm run invoke '{"fail_for_test": true}'

# Check CloudWatch Logs
npm run logs
npm run logs -- --follow           # Follow (equivalent to tail -f)
npm run logs -- --since 60         # Logs from the past 60 minutes
```

## Generating index.html

The repository root URL serves an `index.html` generated from the top-level `README.md`.
This file is automatically generated during `pulumi preview` and `pulumi up`, and deployed to S3 as a `BucketObjectv2` resource.

To generate it independently (e.g., for local preview):

```bash
npm run generate-index-html
# Output: pulumi.out/index.html
```

## npm Scripts Reference

| Script | Description |
|--------|-------------|
| `npm run bootstrap` | Create and configure the S3 backend bucket |
| `npm run restore-config <stack>` | Restore `Pulumi.{stack}.yaml` from the Pulumi state bucket |
| `npm run diff` | Show a unified diff of Lambda sources vs. the deployed version |
| `npm run up:iam` | Deploy only IAM resources (for restricted-permission environments) |
| `npm run destroy` | Run `pulumi destroy` with optional state bucket cleanup |
| `npm run invoke` | Invoke the Lambda function |
| `npm run logs` | View CloudWatch Logs (`--follow` / `--since N`) |
| `npm run confirm-subscription` | Confirm SNS subscription via SDK |
| `npm run generate-index-html` | Generate `pulumi.out/index.html` from README.md |
| `npm run cf-config:set -- --input <json>` | Upload Cloudflare credentials JSON to SSM SecureString |
| `npm run cf-config:show` | Read back Cloudflare credentials from SSM (token redacted) |
| `npm run cf-purge -- --prefix <path>` | Manually purge Cloudflare cache under a path prefix |
| `npm run cf-purge -- --all` | Manually purge the entire Cloudflare zone |
| `npm run cf-analytics` | Summarize Worker request analytics (`--days N`, `--exclude <network>`, `--sql <query>`) |
| `npm test` | Run pure-function unit tests (vitest) |

## Tests

Pure-function unit tests live under `pulumi/tests/` and run with [vitest](https://vitest.dev/):

```bash
cd pulumi
npm test
```

They cover the helpers that are easy to exercise in isolation
(`parseS3Uri`, `deriveOriginUrl`, `validateAptArches`, `validateAptPackages`,
`validateLambdaArch`, `resolveAnalyticsDataset`).
Pulumi resource construction is not unit-tested — `pulumi preview` against a
dev stack is the integration test for that path.

The Worker has its own tests (`node:test`, no extra dependencies):

```bash
cd cloudflare
npm test
```

## Pulumi Config Key Reference

| Key | Required | Default | Description |
|------|:----:|-----------|------|
| `aptAwscliV2:resourcePrefix` | | `apt-awscli-v2` | Common prefix for all resource names |
| `aptAwscliV2:email` | ✅ | — | Maintainer email address |
| `aptAwscliV2:maintainerName` | ✅ | — | Maintainer name |
| `aptAwscliV2:s3Uri` | ✅ | — | S3 URI for the APT repository (e.g., `s3://my-bucket/apt/`) |
| `aws:region` | | SDK default | AWS region (auto-detected from environment variables such as `AWS_REGION` or `~/.aws/config`) |
| `aptAwscliV2:accessLogsS3Uri` | | Disabled | S3 URI for access log delivery (e.g., `s3://my-logs/`). Enables logging when set |
| `aptAwscliV2:accessLogRetentionDays` | | `-1` | Access log retention days (`-1` for indefinite) |
| `aptAwscliV2:ssmParamName` | | `/<resourcePrefix>/private.key` | SSM parameter name for the GPG private key |
| `aptAwscliV2:maxVersions` | | `-1` | Maximum number of pool versions (`-1` for unlimited) |
| `aptAwscliV2:aptArches` | | `[amd64]` | List of APT build target architectures (`amd64` / `arm64`) |
| `aptAwscliV2:aptPackages` | | `[aws-cli, session-manager-plugin]` | List of managed packages (`aws-cli` / `session-manager-plugin`) |
| `aptAwscliV2:lambdaArch` | | `arm64` | Lambda architecture (`x86_64` / `arm64`) |
| `aptAwscliV2:lambdaMemorySize` | | `5120` | Lambda memory size (MB) |
| `aptAwscliV2:lambdaEphemeralStorage` | | `512` | Lambda ephemeral storage (MB, 512–10240). The first 512MB is included at no additional charge |
| `aptAwscliV2:lambdaTimeout` | | `900` | Lambda timeout (seconds) |
| `aptAwscliV2:lambdaThreads` | | `8` | S3 sync / parallel processing thread count |
| `aptAwscliV2:lambdaZstdThreads` | | `4` | zstd compression thread count |
| `aptAwscliV2:lambdaZstdLevel` | | `9` | zstd compression level (1–22) |
| `aptAwscliV2:scheduleCron` | | `cron(0 0 ? * TUE-SAT *)` | EventBridge schedule expression |
| `aptAwscliV2:logRetentionDays` | | `14` | CloudWatch Logs retention days |
| `aptAwscliV2:enableScheduler` | | `true` | Set to `false` to skip EventBridge Scheduler creation |
| `aptAwscliV2:notificationEmail` | | Disabled | Email for Lambda failure notifications. Creates SNS + CloudWatch Alarm when set |
| `aptAwscliV2:cloudflareEnabled` | | `false` | Master switch for Cloudflare integration. When `true`, Pulumi creates a Worker fronting S3 and the Lambda invalidates Cloudflare cache after each S3 update. See [Cloudflare Operations](#cloudflare-operations) |
| `aptAwscliV2:cloudflareAccountId` | conditional | — | Cloudflare account ID. **Required** when `cloudflareEnabled=true` |
| `aptAwscliV2:cloudflareZoneId` | conditional | — | Cloudflare zone ID. **Required** when `cloudflareEnabled=true` |
| `aptAwscliV2:cloudflareSsmParam` | | `/<resourcePrefix>/cloudflare` | SSM SecureString parameter name holding `{"api_token":"..."}` for Lambda cache purge. Override only when sharing parameters across stacks |
| `aptAwscliV2:cloudflareCustomDomain` | | Disabled | Opt-in. Hostname (e.g. `apt-awscli-v2.example.com`). When set, Pulumi binds a `WorkersCustomDomain` and DNS/SSL are auto-managed by Cloudflare |
| `aptAwscliV2:cloudflareAnalyticsEnabled` | | `false` | Opt-in add-on. When `true` (and `cloudflareEnabled=true`), the Worker records request analytics to Workers Analytics Engine. See [Request Analytics](#request-analytics-opt-in-add-on) |
| `aptAwscliV2:cloudflareAnalyticsDataset` | | `<resourcePrefix>_requests` | Analytics Engine dataset name (letters, digits, `_`). The default replaces `-` with `_` (e.g. `apt_awscli_v2_requests`) |

## Cloudflare Operations

Cloudflare integration is **opt-in**. When `aptAwscliV2:cloudflareEnabled=true`,
Pulumi creates a Worker (`apt-awscli-v2-proxy`) that fronts S3 and the
Lambda invalidates the matching edge cache after each S3 update.

When disabled (default), no Cloudflare resources are created and the Lambda
skips cache invalidation entirely.

Request analytics is a separate opt-in add-on on top of this; see
[Request Analytics](#request-analytics-opt-in-add-on).

### Architecture

```
Lambda (cache purge)        Pulumi (Worker deploy)
        │                            │
        ▼                            ▼
   SSM SecureString          CLOUDFLARE_API_TOKEN
   {api_token: "..."}        env var (operator-only,
   ── Lambda token ──        never in Pulumi state)
                             ── Operator token ──
        │                            │
        └────────────┬───────────────┘
                     ▼
              Cloudflare API
```

Two **separate** API tokens are recommended (least privilege):

- **Operator token** — used by `pulumi up` to create/update the Worker.
  Provided to the Pulumi provider via the `CLOUDFLARE_API_TOKEN` env var.
  Never written to Pulumi state.
- **Lambda token** — used by the Lambda at runtime to purge cache. Stored
  encrypted in SSM SecureString (`aptAwscliV2:cloudflareSsmParam`).

If a single token is used for both, scope it to the union of the
permissions below — but separate tokens are safer.

### Required Token Permissions

**Operator token (`CLOUDFLARE_API_TOKEN`):**

| Permission | Scope | When required |
|-----------|-------|---------------|
| `Account → Workers Scripts: Edit` | target account | Always (Worker upload) |
| `Zone → Workers Routes: Edit` | target zone | Only with `cloudflareCustomDomain` |
| `Zone → Zone: Read` | target zone | Only with `cloudflareCustomDomain` |

Create at *My Profile → API Tokens → Create Token → Custom token* in the
Cloudflare dashboard.

**Lambda token (SSM SecureString):**

| Permission | Scope |
|-----------|-------|
| `Zone → Cache Purge` | target zone only |

This token has no other powers — even if the Lambda is compromised, the
attacker cannot deploy or modify the Worker.

**Analytics token (optional, only for `npm run cf-analytics`):**

| Permission | Scope |
|-----------|-------|
| `Account → Account Analytics: Read` | target account |

See [Request Analytics](#request-analytics-opt-in-add-on).

### SSM JSON Schema

```json
{ "api_token": "<cloudflare api token with Cache Purge permission>" }
```

Only the API token is in SSM. Non-secret identifiers (the zone ID and the
Worker's S3 origin URL, derived from `aptAwscliV2:s3Uri`) come from Pulumi
config and are passed to the Lambda as plain env vars.

### Setup

1. **In the Cloudflare dashboard**, look up the **Account ID** and the
   **Zone ID** for your domain. Create the two API tokens described above.

2. **Configure Pulumi** (use `pulumi config set --secret` for nothing —
   none of these values are secret since the Lambda token lives in SSM):

   ```bash
   pulumi config set aptAwscliV2:cloudflareEnabled       true
   pulumi config set aptAwscliV2:cloudflareAccountId     <account-id>
   pulumi config set aptAwscliV2:cloudflareZoneId        <zone-id>
   # opt-in: bind a custom domain (Cloudflare creates DNS + SSL automatically)
   pulumi config set aptAwscliV2:cloudflareCustomDomain  apt-awscli-v2.example.com
   ```

   The Lambda's SSM parameter name defaults to `/<resourcePrefix>/cloudflare`
   (e.g. `/apt-awscli-v2-dev/cloudflare`), so dev and prod stacks do not
   collide. Override with `aptAwscliV2:cloudflareSsmParam` only if you need
   a shared parameter across stacks.

3. **Deploy** with the operator token in the environment:

   ```bash
   export CLOUDFLARE_API_TOKEN=<operator-token>
   pulumi up
   ```

4. **Upload the Lambda token to SSM** (after `pulumi up` so the IAM
   permissions on the SSM parameter exist):

   ```bash
   npm run cf-config:set -- --token "<lambda-token>"
   # or from a JSON file: npm run cf-config:set -- --input cloudflare.json
   npm run cf-config:show          # verify (token is redacted in output)
   ```

After this, every Lambda run that updates S3 will purge the corresponding
objects at the Cloudflare edge.

### How Purge Targets the Cache

The Worker serves `https://<custom domain>/<path>` by fetching
`<ORIGIN_BASE_URL>/<path>` (the S3 origin) with `cacheEverything`, so the
edge cache entry belongs to the **S3 origin URL**, not the public URL.
Purging the public URL does nothing. A single-file purge of the origin URL
did not evict the entry either (checked against production on 2026-12-04),
while purge by prefix did. The Lambda therefore sends each created, updated
or deleted key as a purge-by-prefix entry `<bucket>.s3.amazonaws.com/<s3
prefix>/<path>` (up to 100 per request; the Free plan allows 5 purge
requests per minute per account).

To check that a purge worked, request a file twice and look at
`cf-cache-status`: the first response after the purge should be `MISS`.

```bash
curl -sI https://<custom domain>/dists/stable/InRelease | grep -i cf-cache-status
```

### Failure Behavior

If a purge fails after a successful S3 update, the Lambda fails the
invocation. This surfaces through the existing SNS alarm so an operator
is paged. The cache also self-heals within 24h via the
`Cache-Control: public, max-age=86400` TTL on `dists/**` objects, so the
worst case is one stale day, not indefinite staleness.

### Worker Source and Local Debugging

The Worker source lives in [`../cloudflare/index.js`](../../cloudflare/index.js)
and is uploaded by Pulumi at `pulumi up` time. **Do not run
`wrangler deploy`** — it would conflict with Pulumi state.

Local development uses `wrangler dev` against a `.dev.vars` file (gitignored):

```bash
cd cloudflare
cp .dev.vars.example .dev.vars   # then set ORIGIN_BASE_URL
npm run dev                       # http://localhost:8787
```

Recommended cycle:

```
1. Edit cloudflare/index.js
2. cd cloudflare && npm run dev          # local validation
3. cd ../pulumi && pulumi preview        # confirm the WorkersScript content diff
4. pulumi up                              # deploy
5. cd ../cloudflare && npm run tail      # observe production logs
6. curl -I https://<your-custom-domain>/ # smoke-test
```

### Manual Purge (Development)

To clear cache for a specific path without waiting for the TTL:

```bash
npm run cf-purge -- --prefix dists/
npm run cf-purge -- --prefix pool/main/awscli-v2/
npm run cf-purge -- --prefix '' --dry-run     # show the prefix that would be purged
npm run cf-purge -- --all                      # purge entire zone
```

The tool sends one purge-by-prefix entry for the S3 origin path
(`<bucket>.s3.amazonaws.com/<s3 prefix>/<path>`), which also clears cached
404 responses for objects that do not exist in S3.

### Request Analytics (Opt-in Add-on)

The Worker can record one data point per request in
[Workers Analytics Engine](https://developers.cloudflare.com/analytics/analytics-engine/),
which lets you estimate how many machines use the repository. S3 access
logs cannot answer that: the Worker does not forward client IPs or
User-Agents to S3, and cache hits never reach S3.

The add-on only takes effect when `cloudflareEnabled=true`. When it is off,
the Worker has no `ANALYTICS` binding and records nothing.

```bash
pulumi config set aptAwscliV2:cloudflareAnalyticsEnabled true
pulumi up
```

The operator token needs no extra permission, and Cloudflare creates the
dataset (default `<resourcePrefix>_requests`, e.g. `apt_awscli_v2_requests`)
on the first write. The Workers Free plan includes 100,000 data points per
day, and data is kept for three months.

**What is recorded** (column layout is also documented in
[`cloudflare/index.js`](../cloudflare/index.js); columns are positional):

| Column | Content |
|--------|---------|
| `index1` | Client network: IPv4 `/24` or IPv6 `/48`. Full IP addresses are not stored |
| `blob1` | Kind: `deb` / `dists` / `key` (`public.key`) / `html` (`index.html`) / `other` |
| `blob2` | Request path |
| `blob3`–`blob5` | Package name, version, architecture (`.deb`; architecture also for `dists/.../binary-<arch>/`) |
| `blob6` | APT version from the User-Agent (empty for non-APT clients) |
| `blob7` | User-Agent |
| `blob8`–`blob10` | Country, Cloudflare colo, AS organization |
| `blob11` | HTTP method |
| `blob12` | `CF-Cache-Status` of the origin fetch |
| `double1`–`double3` | HTTP status, response bytes, ASN |

**Querying.** Create a token with `Account → Account Analytics: Read` and run:

```bash
export CLOUDFLARE_ANALYTICS_TOKEN=<analytics-read-token>   # falls back to CLOUDFLARE_API_TOKEN
npm run cf-analytics                                       # last 30 days
npm run cf-analytics -- --days 7 --exclude 203.0.113.0/24  # exclude your own network (repeatable)
npm run cf-analytics -- --sql "SELECT blob2 AS path, SUM(_sample_interval) AS n
  FROM {dataset} WHERE blob1 = 'deb' GROUP BY path ORDER BY n DESC"
```

The default report shows requests by kind, APT clients per day, `.deb`
downloads per package and architecture, APT versions, and the top APT client
networks. APT requests are identified by the `APT-HTTP` User-Agent.

Counts are **networks, not people**: machines behind the same NAT or `/24`
are merged, and CI runners that use many addresses are counted several
times. Exclude your own networks with `--exclude` to see external usage.

## Resource Name Derivation Rules

With `resourcePrefix = "your-prefix"` and `s3Uri = "s3://your-apt-bucket/apt/"`:

| Resource | Name |
|---------|------|
| S3 Bucket | `your-apt-bucket` (bucket portion of `s3Uri`) |
| SSM Parameter | `/your-prefix/private.key` |
| Lambda Function | `your-prefix-lambda` |
| IAM Role (for Lambda) | `your-prefix-lambda-role` |
| IAM Role (for Scheduler) | `your-prefix-scheduler-role` |
| EventBridge Schedule | `your-prefix-schedule` |
| CloudWatch Log Group | `/aws/lambda/your-prefix-lambda` |

## Versioning

This project uses [Semantic Versioning](https://semver.org/) with a single version for the entire project.

- **Source of truth**: `pulumi/package.json` (`"version"` field)
- **Git tag format**: `vX.Y.Z` (created after successful deploy)
- `lambda/Cargo.toml` version is set to `0.0.0` (not managed independently)

### Release Workflow

Releases are made from `develop` with [`tools/release.sh`](../tools/README.md#releasesh)
(or `tools/update-and-release.sh` to update dependencies first). It bumps the
patch version when the current version is already tagged, deploys
(`pulumi up` + invoke), merges `develop` into `main`, tags `vX.Y.Z`, and
fast-forwards `develop`.

For a **minor or major** release, bump the version yourself first; since the
new version is not tagged yet, `release.sh` reuses it instead of bumping:

```bash
cd pulumi
npm version minor   # or major; updates package.json / package-lock.json, no git tag (.npmrc)
cd ..
git add pulumi/package.json pulumi/package-lock.json
git commit -m "chore: bump version to X.Y.0"
tools/release.sh
```

## Redeploying After Lambda Source Updates

After editing `../lambda/src/` or similar files, simply run `pulumi up` from this directory.
It automatically detects source file changes by hash and runs `cargo make build` to update the Lambda code.

```bash
cd pulumi  # this directory
pulumi up
```

## Previewing Changes (preview)

Review which resources will be changed before running `pulumi up`.

```bash
cd pulumi  # this directory
pulumi preview
```

`pulumi preview` makes no changes to AWS and displays the following:

- `+ create` — new resources to be created
- `~ update` — resources to be modified (with before/after diff)
- `- delete` — resources to be deleted
- `+-replace` — resources to be deleted and recreated (requires attention)

On the first deployment, all resources appear as `+ create`.

### Viewing Currently Deployed Resources

```bash
pulumi stack
```

### Viewing Details of Individual Resources

```bash
pulumi stack export   # Outputs the entire state as JSON
```
