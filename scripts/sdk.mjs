// Run via proof.py sdk. Never print SDK errors: they can include request headers.
import assert from "node:assert/strict";
import { generateKeyPairSync } from "node:crypto";
import { writeFileSync } from "node:fs";
import { createInterface } from "node:readline";
import { createAppAuth } from "@octokit/auth-app";
import { Octokit } from "@octokit/rest";
import { GitApi } from "azure-devops-node-api/GitApi.js";
import { getBearerHandler } from "azure-devops-node-api/WebApi.js";
import { GitVersionType } from "azure-devops-node-api/interfaces/GitInterfaces.js";

let phase = "initialization";
const repo = { owner: "OcTo", repo: "dOcS" };

async function github(octokit, baseUrl) {
  const api = octokit.rest.repos;
  phase = "App installation";
  const grant = await octokit.auth({ type: "installation" });
  assert.equal(grant.installationId, 42);
  const { data: metadata } = await api.get(repo);
  assert.equal(metadata.full_name, "octo/docs");
  assert.equal(metadata.owner.type, "Organization");
  phase = "getContent";
  const file = await api.getContent({ ...repo, ref: "preview", path: "README.md" });
  assert.equal(Buffer.from(file.data.content, "base64").toString(), "# Preview\n");
  phase = "getCommit";
  const { data: tip } = await api.getCommit({ ...repo, ref: "preview" });
  assert.equal(tip.files[0].filename, "README.md");
  assert.equal(tip.commit.author.email, "fixture@example.invalid");
  const parent = tip.parents[0].sha;
  phase = "compareCommits";
  const { data: diff } = await api.compareCommits({ ...repo, base: "main", head: "preview" });
  assert.equal(diff.base_commit.sha, parent);
  assert.equal(diff.html_url, `${baseUrl}/octo/docs/compare/main...preview`);
  assert.equal(diff.commits[0].sha, tip.sha);
  assert.equal(diff.files[0].status, "modified");
  phase = "listCommits";
  const query = { ...repo, sha: "preview", author: tip.commit.author.email, per_page: 1,
    since: "2023-11-14T22:13:19Z", until: "2023-11-14T22:13:22Z" };
  const first = await api.listCommits(query);
  for (const [, link] of first.headers.link.matchAll(/<([^>]+)>/g)) {
    assert.equal(new URL(link).origin, baseUrl);
  }
  const last = first.headers.link.match(/<([^>]+)>; rel="last"/)[1];
  assert.equal((await octokit.request(last)).data[0].sha, parent);
  assert.deepEqual((await octokit.paginate(api.listCommits, query)).map(c => c.sha), [tip.sha, parent]);
  assert.equal((await api.listCommits({ ...query, author: "missing" })).data.length, 0);
  return grant.token;
}

async function azure(base) {
  const api = new GitApi(`${base}/acme`, [getBearerHandler("azforge-reader", false)], { allowRedirects: false });
  const main = { versionType: GitVersionType.Branch, version: "main" };
  const preview = { ...main, version: "preview" };
  phase = "Azure discovery and getCommitsBatch";
  const history = await api.getCommitsBatch({ itemVersion: preview }, "docs", "site");
  assert.equal(history.length, 2);
  const [tip, parent] = history.map(c => c.commitId);
  assert.equal(history[0].remoteUrl, `${base}/acme/site/_git/docs/commit/${tip}`);
  assert.equal(history[0].parents[0], parent);
  phase = "compareVersion";
  // compareVersion starts the walk; itemVersion is the excluded history.
  // https://learn.microsoft.com/en-us/rest/api/azure/devops/git/commits/get-commits-batch?view=azure-devops-rest-7.1#request-body
  const range = await api.getCommitsBatch({ itemVersion: main, compareVersion: preview }, "docs", "site");
  assert.deepEqual(range.map(c => c.commitId), [tip]);
  phase = "getChanges";
  const changes = await api.getChanges(tip, "docs", "site", 1, 0);
  assert.equal(changes.changes[0].item.path, "/README.md");
  assert.equal(changes.changeCounts.Edit, 1);
  phase = "getCommit";
  assert.equal((await api.getCommit(tip, "docs", "site", 1)).changes[0].item.path, "/README.md");
  phase = "getCommitDiffs";
  const target = { versionType: GitVersionType.Commit, version: tip };
  const diff = await api.getCommitDiffs("docs", "site", true, 5, 0, main, target);
  assert.equal(diff.targetCommit, tip);
  assert.equal(diff.baseCommit, parent);
  assert.equal(diff.changes[0].item.path, "/README.md");
  phase = "getItem root";
  const root = await api.getItem("docs", "/", "site");
  assert.equal(root.isFolder, true);
  assert.equal(root.commitId, parent);
  phase = "getItem version";
  const file = await api.getItem("docs", "/README.md", "site", undefined, undefined,
    false, false, false, target, true);
  assert.equal(file.commitId, tip);
  assert.equal(file.content, "# Preview\n");
}

async function check() {
  const { privateKey, publicKey } = generateKeyPairSync("rsa", { modulusLength: 2048 });
  writeFileSync("public.pem", publicKey.export({ type: "spki", format: "pem" }), { flag: "wx", mode: 0o600 });
  const lines = createInterface({ input: process.stdin })[Symbol.asyncIterator]();
  async function endpoint(marker) {
    console.log(marker);
    const { value } = await lines.next();
    assert.match(value, /^http:\/\/127\.0\.0\.1:\d+$/);
    return value;
  }
  const baseUrl = await endpoint("ready");
  const octokit = new Octokit({
    baseUrl, authStrategy: createAppAuth,
    auth: { appId: 12345, installationId: 42, privateKey: privateKey.export({ type: "pkcs8", format: "pem" }) },
    log: { debug() {}, info() {}, warn() {}, error() {} },
  });
  const cached = await github(octokit, baseUrl);
  await azure(baseUrl);
  phase = "cached installation after restart";
  const restarted = await endpoint("restart");
  assert.ok(cached === (await octokit.auth({ type: "installation" })).token);
  const read = () => octokit.rest.repos.getContent({ ...repo, path: "README.md", baseUrl: restarted });
  assert.equal((await read()).status, 200);
  phase = "revoke cached installation";
  await octokit.rest.apps.revokeInstallationAccessToken({ baseUrl: restarted });
  await assert.rejects(read, { status: 401 });
  console.log("done");
}

setTimeout(() => process.exit(1), 240000).unref();
check().then(() => process.exit(0), error => {
  console.error(`Failed: ${phase} (${error.status ?? error.statusCode ?? error.name})`);
  process.exit(1);
});
