const assert = require('node:assert');
const crypto = require('node:crypto');
const fs = require('node:fs');
const http = require('node:http');
const os = require('node:os');
const path = require('node:path');
const { spawnSync } = require('node:child_process');
const { test, before, after } = require('node:test');

const { downloadVerified, parseChecksums } = require('../install.js');

const BINARY = Buffer.from('fake fusillade binary \x00\x01\x02');
const sha = (b) => crypto.createHash('sha256').update(b).digest('hex');

let server;
let baseUrl;
let tmp;

before(async () => {
    tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'fusi-npm-'));
    server = http.createServer((req, res) => {
        const routes = {
            // Release with a correct checksum, reached through a redirect
            '/good/SHA256SUMS': () => res.end(`${sha(BINARY)}  fusillade-linux-x64\n`),
            '/good/fusillade-linux-x64': () => {
                res.writeHead(307, { Location: '/blob/fusillade-linux-x64' });
                res.end();
            },
            '/blob/fusillade-linux-x64': () => res.end(BINARY),
            // Checksum file lists a different digest (tampered binary)
            '/bad/SHA256SUMS': () => res.end(`${'0'.repeat(64)}  fusillade-linux-x64\n`),
            '/bad/fusillade-linux-x64': () => res.end(BINARY),
            // Checksum file doesn't list the artifact
            '/nosum/SHA256SUMS': () => res.end(`${sha(BINARY)}  other-file\n`),
        };
        const handler = routes[req.url];
        if (handler) handler();
        else {
            res.writeHead(404);
            res.end();
        }
    });
    await new Promise((r) => server.listen(0, '127.0.0.1', r));
    baseUrl = `http://127.0.0.1:${server.address().port}`;
});

after(() => {
    server.close();
    fs.rmSync(tmp, { recursive: true, force: true });
});

test('parseChecksums reads sha256sum output', () => {
    const a = 'a'.repeat(64);
    const b = 'B'.repeat(64);
    assert.deepStrictEqual(parseChecksums(`${a}  one\n${b} *two.exe\n\ngarbage\n`), {
        one: a,
        'two.exe': 'b'.repeat(64),
    });
});

test('verified download follows redirects and installs the binary', async () => {
    const dest = path.join(tmp, 'good-bin');
    await downloadVerified(`${baseUrl}/good`, 'fusillade-linux-x64', dest);
    assert.deepStrictEqual(fs.readFileSync(dest), BINARY);
    if (process.platform !== 'win32') {
        assert.ok(fs.statSync(dest).mode & 0o100, 'binary is executable');
    }
    assert.ok(!fs.existsSync(`${dest}.download`));
});

test('checksum mismatch fails and leaves nothing behind', async () => {
    const dest = path.join(tmp, 'bad-bin');
    await assert.rejects(
        downloadVerified(`${baseUrl}/bad`, 'fusillade-linux-x64', dest),
        /Checksum mismatch/
    );
    assert.ok(!fs.existsSync(dest));
    assert.ok(!fs.existsSync(`${dest}.download`));
});

test('missing checksum entry fails', async () => {
    const dest = path.join(tmp, 'nosum-bin');
    await assert.rejects(
        downloadVerified(`${baseUrl}/nosum`, 'fusillade-linux-x64', dest),
        /No checksum/
    );
    assert.ok(!fs.existsSync(dest));
});

test('missing release fails with the HTTP status', async () => {
    const dest = path.join(tmp, 'missing-bin');
    await assert.rejects(
        downloadVerified(`${baseUrl}/missing`, 'fusillade-linux-x64', dest),
        /HTTP 404/
    );
    assert.ok(!fs.existsSync(dest));
});

/** Run the npm shim against a fake fusillade-bin shell script. */
function runShim(fakeBody) {
    const dir = fs.mkdtempSync(path.join(tmp, 'shim-'));
    fs.copyFileSync(path.join(__dirname, '..', 'bin', 'fusillade'), path.join(dir, 'fusillade'));
    fs.writeFileSync(path.join(dir, 'fusillade-bin'), `#!/bin/sh\n${fakeBody}\n`, { mode: 0o755 });
    return spawnSync(process.execPath, [path.join(dir, 'fusillade'), 'arg1'], { encoding: 'utf8' });
}

test('shim passes arguments and exit code through', { skip: process.platform === 'win32' }, () => {
    const r = runShim('echo "got $1"; exit 3');
    assert.strictEqual(r.stdout.trim(), 'got arg1');
    assert.strictEqual(r.status, 3);
});

test('shim reports a signal-killed binary as killed, not success', { skip: process.platform === 'win32' }, () => {
    const r = runShim('kill -TERM $$');
    assert.strictEqual(r.status, null);
    assert.strictEqual(r.signal, 'SIGTERM');
});
