import { createPublicKey, publicDecrypt, publicEncrypt } from 'node:crypto';
import { readFile, readdir } from 'node:fs/promises';
import { basename, join } from 'node:path';

const [directory, origin] = process.argv.slice(2);
if (!directory || !origin) throw new Error('Release directory and server origin are required');
const key = createPublicKey(await readFile('public.pem'));
const response = await fetch(new URL('/release/get_token', origin));
if (!response.ok) throw new Error('Release token request failed');
const challenge = await response.json();
const token = publicDecrypt(key, Buffer.from(challenge.token, 'hex'));
const files = (await readdir(directory)).filter(name => name.endsWith('.nupkg') || name.endsWith('.AppImage') || name.endsWith('.exe') || name.endsWith('.dmg') || name.endsWith('.zip') || name.startsWith('signed-msrp-launcher-'))
    .sort((a, b) => Number(a.startsWith('signed-')) - Number(b.startsWith('signed-')));
if (!files.some(name => name.endsWith('.nupkg')) || !files.some(name => name.startsWith('signed-msrp-launcher-')))
    throw new Error('Release package or signed feed missing');
for (const name of files) {
    const url = new URL('/release/upload', origin);
    url.searchParams.set('encryptedToken', publicEncrypt(key, token).toString('hex'));
    const result = await fetch(url, {
        method: 'POST',
        headers: { 'content-disposition': basename(name), 'content-type': 'buffer' },
        body: await readFile(join(directory, name)),
    });
    if (!result.ok) throw new Error(`Upload failed for ${name}: ${result.status}`);
    console.log(`Uploaded ${name}`);
}
