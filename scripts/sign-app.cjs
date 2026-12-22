// proof.py supplies this program on stdin and captures the private response pipe.
const { generateKeyPairSync, sign } = require("node:crypto");
const { writeFileSync } = require("node:fs");
if (process.argv[1] !== "-" || process.stdout.isTTY) process.exit(2);

const { privateKey, publicKey } = generateKeyPairSync("rsa", { modulusLength: 2048 });
writeFileSync(process.argv[2], publicKey.export({ type: "spki", format: "pem" }), {
  flag: "wx",
  mode: 0o600,
});
const encode = (value) => Buffer.from(JSON.stringify(value)).toString("base64url");
const now = Math.floor(Date.now() / 1000);
const header = encode({ alg: "RS256", typ: "JWT" });
const claims = encode({ iss: "12345", iat: now - 60, exp: now + 600 });
const input = `${header}.${claims}`;
const signature = sign("RSA-SHA256", Buffer.from(input), privateKey);
process.stdout.write(`${input}.${signature.toString("base64url")}`);
