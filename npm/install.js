const crypto = require('crypto');
const fs = require('fs');
const http = require('http');
const https = require('https');
const path = require('path');
const packageJson = require('./package.json');

const BIN_DIR = path.join(__dirname, 'bin');

const MAPPING = {
    'darwin-x64': 'fusillade-macos-x64',
    'darwin-arm64': 'fusillade-macos-arm64',
    'linux-x64': 'fusillade-linux-x64',
    'win32-x64': 'fusillade-windows-x64.exe'
};

const MAX_REDIRECTS = 10;

/** GET a URL, following redirects, and resolve with the final response. */
function get(url, redirects = 0) {
    return new Promise((resolve, reject) => {
        const client = url.startsWith('https:') ? https : http;
        client.get(url, (res) => {
            if ([301, 302, 303, 307, 308].includes(res.statusCode) && res.headers.location) {
                res.resume();
                if (redirects >= MAX_REDIRECTS) {
                    return reject(new Error(`Too many redirects fetching ${url}`));
                }
                const next = new URL(res.headers.location, url).toString();
                if (url.startsWith('https:') && !next.startsWith('https:')) {
                    return reject(new Error(`Refusing to follow HTTPS -> HTTP redirect to ${next}`));
                }
                return resolve(get(next, redirects + 1));
            }
            if (res.statusCode !== 200) {
                res.resume();
                return reject(new Error(`HTTP ${res.statusCode} fetching ${url}`));
            }
            resolve(res);
        }).on('error', reject);
    });
}

async function fetchText(url) {
    const res = await get(url);
    let body = '';
    res.setEncoding('utf8');
    for await (const chunk of res) body += chunk;
    return body;
}

/** Parse `sha256sum` output into { fileName: hexDigest }. */
function parseChecksums(text) {
    const sums = {};
    for (const line of text.split('\n')) {
        const m = line.trim().match(/^([0-9a-fA-F]{64})\s+\*?(.+)$/);
        if (m) sums[m[2].trim()] = m[1].toLowerCase();
    }
    return sums;
}

/**
 * Download `<baseUrl>/<artifactName>` to `destPath`, verifying it against
 * `<baseUrl>/SHA256SUMS`. Nothing is left at `destPath` unless verification
 * passes.
 */
async function downloadVerified(baseUrl, artifactName, destPath) {
    const sums = parseChecksums(await fetchText(`${baseUrl}/SHA256SUMS`));
    const expected = sums[artifactName];
    if (!expected) {
        throw new Error(`No checksum for ${artifactName} in ${baseUrl}/SHA256SUMS`);
    }

    const tmpPath = `${destPath}.download`;
    try {
        const res = await get(`${baseUrl}/${artifactName}`);
        const hash = crypto.createHash('sha256');
        await new Promise((resolve, reject) => {
            const file = fs.createWriteStream(tmpPath, { mode: 0o755 });
            res.on('data', (chunk) => hash.update(chunk));
            res.on('error', reject);
            file.on('error', reject);
            file.on('finish', resolve);
            res.pipe(file);
        });
        const actual = hash.digest('hex');
        if (actual !== expected) {
            throw new Error(`Checksum mismatch for ${artifactName}: expected ${expected}, got ${actual}`);
        }
        fs.renameSync(tmpPath, destPath);
        if (process.platform !== 'win32') fs.chmodSync(destPath, 0o755);
    } finally {
        fs.rmSync(tmpPath, { force: true });
    }
}

async function main() {
    const key = `${process.platform}-${process.arch}`;
    const artifactName = MAPPING[key];
    if (!artifactName) {
        console.error(`Fusillade has no prebuilt binary for ${key}.`);
        console.error(`Supported: ${Object.keys(MAPPING).join(', ')}.`);
        console.error('You can build from source: cargo install --git https://github.com/Fusillade-io/Fusillade');
        process.exit(1);
    }

    const version = packageJson.version;
    const baseUrl = `https://github.com/Fusillade-io/Fusillade/releases/download/v${version}`;
    const binName = process.platform === 'win32' ? 'fusillade-bin.exe' : 'fusillade-bin';

    console.log(`Downloading Fusillade v${version} for ${key}...`);
    fs.mkdirSync(BIN_DIR, { recursive: true });
    try {
        await downloadVerified(baseUrl, artifactName, path.join(BIN_DIR, binName));
    } catch (err) {
        console.error(`Failed to install Fusillade: ${err.message}`);
        process.exit(1);
    }
    console.log('Download verified and installed.');
}

if (require.main === module) {
    main();
}

module.exports = { downloadVerified, parseChecksums, MAPPING };
