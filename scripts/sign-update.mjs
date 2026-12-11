// Firma el instalador de una versión para el actualizador de KebiLive.
//
//   node scripts/sign-update.mjs <instalador> <versión>     → escribe <instalador>.sig
//   node scripts/sign-update.mjs --new-key <archivo>         → crea un par de claves
//
// La clave secreta (32 bytes en hex) llega en KEBILIVE_UPDATE_KEY; en GitHub es
// un secreto del repositorio. La pública va en resources/update.pub.
// Se firma «kebilive-update\n<versión>\n<sha256 del instalador>».
import { createHash, createPrivateKey, generateKeyPairSync, sign } from 'node:crypto';
import { readFileSync, writeFileSync, existsSync } from 'node:fs';

// PKCS#8 de una clave Ed25519 a partir de su semilla de 32 bytes.
const PKCS8_PREFIX = Buffer.from('302e020100300506032b657004220420', 'hex');

function publicHex(key) {
  // La pública en DER SPKI acaba con sus 32 bytes.
  const der = key.export ? key.export({ type: 'spki', format: 'der' }) : key;
  return der.subarray(der.length - 32).toString('hex');
}

const [first, second] = process.argv.slice(2);
if (first === '--new-key') {
  if (!second || existsSync(second)) {
    console.error('Uso: --new-key <archivo nuevo> (no se sobrescribe uno que exista)');
    process.exit(2);
  }
  const { privateKey, publicKey } = generateKeyPairSync('ed25519');
  const der = privateKey.export({ type: 'pkcs8', format: 'der' });
  writeFileSync(second, der.subarray(der.length - 32).toString('hex') + '\n', { mode: 0o600 });
  // Sólo la pública sale por pantalla.
  console.log(publicHex(publicKey));
  process.exit(0);
}

const [setup, version] = [first, second];
const seed = (process.env.KEBILIVE_UPDATE_KEY || '').trim();
if (!setup || !version || !/^[0-9a-f]{64}$/i.test(seed)) {
  console.error('Uso: KEBILIVE_UPDATE_KEY=<hex> node scripts/sign-update.mjs <instalador> <versión>');
  process.exit(2);
}
const key = createPrivateKey({ key: Buffer.concat([PKCS8_PREFIX, Buffer.from(seed, 'hex')]), format: 'der', type: 'pkcs8' });
const sha = createHash('sha256').update(readFileSync(setup)).digest('hex');
const message = Buffer.from(`kebilive-update\n${version.replace(/^v/, '')}\n${sha}`);
writeFileSync(`${setup}.sig`, sign(null, message, key).toString('hex') + '\n');
console.log(`${setup}.sig`);
