/**
 * cf-purge.ts
 *
 * Manually invalidate Cloudflare edge cache for objects under a given path
 * prefix. Reads the API token from the SSM SecureString parameter
 * configured in `aptAwscliV2:cloudflareSsmParam`, plus the zone ID and
 * aptAwscliV2:s3Uri from Pulumi config (non-secret).
 *
 * The edge cache is keyed by the S3 origin URL the Worker fetches, so this
 * sends one purge-by-prefix entry `<origin host>/<repo prefix>/<path>`
 * (single-file purge by URL does not evict those entries; see
 * lambda/src/cloudflare.rs).
 *
 * Useful during development when the Lambda did not run (no S3 diff) but
 * the cache needs to be cleared anyway.
 *
 * Usage:
 *   npm run cf-purge -- --prefix dists/
 *   npm run cf-purge -- --prefix pool/main/awscli-v2/
 *   npm run cf-purge -- --prefix ''            # everything under repo prefix
 *   npm run cf-purge -- --all                  # purge_everything for the zone
 *   npm run cf-purge -- --prefix dists/ --dry-run
 */

import {
    SSMClient,
    GetParameterCommand,
} from "@aws-sdk/client-ssm";
import { deriveOriginUrl } from "../src/cloudflare";
import { addErrorContext, getCloudflareSsmParamName, getConfig, handleError } from "./preflight";

interface Args {
    prefix?: string;
    all:     boolean;
    dryRun:  boolean;
}

function parseArgs(argv: string[]): Args {
    const args: Args = { all: false, dryRun: false };
    for (let i = 2; i < argv.length; i++) {
        const a = argv[i];
        if (a === "--prefix")        args.prefix = argv[++i] ?? "";
        else if (a === "--all")      args.all    = true;
        else if (a === "--dry-run")  args.dryRun = true;
        else {
            process.stderr.write(`Unknown argument: ${a}\n`);
            usage();
            process.exit(1);
        }
    }
    if (!args.all && args.prefix === undefined) {
        usage();
        process.exit(1);
    }
    if (args.all && args.prefix !== undefined) {
        process.stderr.write("Error: --all and --prefix are mutually exclusive.\n");
        process.exit(1);
    }
    return args;
}

function usage(): void {
    process.stderr.write(
        "Usage:\n" +
        "  npm run cf-purge -- --prefix <path>      Purge all objects under <path>\n" +
        "  npm run cf-purge -- --prefix ''          Purge everything under repo prefix\n" +
        "  npm run cf-purge -- --all                Purge entire Cloudflare zone\n" +
        "  npm run cf-purge -- --prefix <path> --dry-run\n"
    );
}

async function loadApiToken(paramName: string): Promise<string> {
    const ssm = new SSMClient({});
    addErrorContext(ssm);
    const resp = await ssm.send(new GetParameterCommand({
        Name:           paramName,
        WithDecryption: true,
    }));
    const value = resp.Parameter?.Value;
    if (!value) throw new Error(`SSM parameter ${paramName} has no value`);
    const obj = JSON.parse(value) as { api_token?: string };
    if (!obj.api_token) throw new Error(`SSM parameter ${paramName} is missing api_token`);
    return obj.api_token;
}

async function purge(
    apiToken: string,
    zoneId:   string,
    body:     Record<string, unknown>,
): Promise<void> {
    const url = `https://api.cloudflare.com/client/v4/zones/${zoneId}/purge_cache`;
    const resp = await fetch(url, {
        method: "POST",
        headers: {
            "authorization": `Bearer ${apiToken}`,
            "content-type":  "application/json",
        },
        body: JSON.stringify(body),
    });
    const text = await resp.text();
    if (!resp.ok) {
        throw new Error(`Cloudflare purge HTTP ${resp.status}: ${text}`);
    }
    let parsed: { success?: boolean };
    try {
        parsed = JSON.parse(text);
    } catch {
        throw new Error(`Cloudflare purge returned non-JSON response: ${text}`);
    }
    if (!parsed.success) {
        throw new Error(`Cloudflare purge returned success=false: ${text}`);
    }
}

async function main(): Promise<void> {
    const args = parseArgs(process.argv);

    const ssmParam = getCloudflareSsmParamName();
    const zoneId = getConfig("aptAwscliV2:cloudflareZoneId");
    if (!zoneId) {
        throw new Error("aptAwscliV2:cloudflareZoneId is not set in Pulumi config");
    }
    const s3Uri = getConfig("aptAwscliV2:s3Uri");
    if (!s3Uri) throw new Error("aptAwscliV2:s3Uri is not set in Pulumi config");

    if (args.all) {
        console.log(`Purging entire Cloudflare zone (${zoneId})`);
        if (args.dryRun) {
            console.log(`[dry-run] would POST purge_everything: true`);
            return;
        }
        await purge(await loadApiToken(ssmParam), zoneId, { purge_everything: true });
        console.log(`OK: zone ${zoneId} purged`);
        return;
    }

    // Purge-by-prefix entries carry no scheme: <host>/<path>.
    const originBase = deriveOriginUrl(s3Uri).replace(/^https?:\/\//, "");
    const userPrefix = (args.prefix ?? "").replace(/^\/+/, "");
    const prefix = `${originBase}/${userPrefix}`;

    if (args.dryRun) {
        console.log(`[dry-run] would purge prefix: ${prefix}`);
        return;
    }
    await purge(await loadApiToken(ssmParam), zoneId, { prefixes: [prefix] });
    console.log(`OK: purged prefix ${prefix}`);
}

main().catch(handleError);
