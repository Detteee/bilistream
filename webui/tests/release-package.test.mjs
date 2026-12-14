import test from 'node:test';
import assert from 'node:assert/strict';
import { access, constants, cp, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { execFileSync } from 'node:child_process';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';

const repository = fileURLToPath(new URL('../../', import.meta.url));
const scripts = join(repository, '.github/scripts');

test('both binaries and the desktop configuration use the version with bilingual release notes', async () => {
  const { version } = JSON.parse(await readFile(join(repository, 'src-tauri/tauri.conf.json'), 'utf8'));
  for (const file of ['Cargo.toml', 'src-tauri/Cargo.toml']) {
    const manifest = await readFile(join(repository, file), 'utf8');
    assert.equal(manifest.match(/^version\s*=\s*"([^"]+)"/m)?.[1], version, file);
  }
  const notes = await readFile(join(repository, `release-notes/v${version}.md`), 'utf8');
  assert.match(notes, /## Highlights/);
  assert.match(notes, /## 更新摘要/);
});

const tag = 'v0.0.0-test';
const root = `release/${tag}`;

function publish(directory, exists) {
  const stub = String.raw`
    exec 3>&1
    gh() {
      printf '%s\0' "$@" '' >&3
      [[ "$2" != view || "$EXISTS" == 1 ]]
    }
    source "$1"
  `;
  const output = execFileSync('/bin/bash', ['-c', stub, 'test', join(scripts, 'publish-release.sh')], {
    cwd: directory, env: { PATH: '', TAG: tag, EXISTS: exists ? '1' : '0' }, encoding: 'utf8', stdio: 'pipe',
  });
  return output.split('\0\0').filter(Boolean).map(line => parseArgs({
    args: line.split('\0'), allowPositionals: true,
    options: {title:{type:'string'}, 'notes-file':{type:'string'}, clobber:{type:'boolean'}},
  }));
}

test('creating and retrying a release attach the same notes and assets', { skip: process.platform !== 'linux' }, async context => {
  const directory = await mkdtemp(join(tmpdir(), 'bilistream-publish-'));
  context.after(() => rm(directory, { recursive: true, force: true }));
  const notes = `release-notes/${tag}.md`;
  const assets = ['bilistream_linux.tar.gz', 'bilistream_windows.zip', 'SHA256SUMS'].map(file => `${root}/${file}`);
  await mkdir(join(directory, root), { recursive:true });
  await mkdir(join(directory, 'release-notes'));
  for (const path of assets) await writeFile(join(directory, path), 'fixture');
  await writeFile(join(directory, notes), '');
  assert.throws(() => publish(directory, false), /Missing or empty release file/);
  await writeFile(join(directory, notes), 'Release notes');
  const [lookup, create] = publish(directory, false);
  const [retry, edit, upload] = publish(directory, true);
  assert.deepEqual(lookup.positionals, ['release', 'view', tag]);
  assert.deepEqual(retry, lookup);
  assert.deepEqual(create.positionals, ['release', 'create', tag, ...assets]);
  assert.deepEqual(edit.positionals, ['release', 'edit', tag]);
  for (const command of [create, edit]) {
    assert.equal(command.values.title, `Bilistream ${tag}`);
    assert.equal(command.values['notes-file'], notes);
  }
  assert.deepEqual(upload.positionals, ['release', 'upload', tag, ...assets]);
  assert.equal(upload.values.clobber, true);
});

test('release archives contain runnable product assets and guides without development or installation data', { skip: process.platform !== 'linux' }, async context => {
  const directory = await mkdtemp(join(tmpdir(), 'bilistream-package-'));
  context.after(() => rm(directory, { recursive: true, force: true }));
  for (const name of ['README.md', 'README.zh_CN.md', 'LICENSE', 'assets', 'docs', 'webui/dist', 'webui/public-dist']) {
    await mkdir(join(directory, name, '..'), { recursive: true });
    await cp(join(repository, name), join(directory, name), { recursive: true });
  }
  for (const name of ['bins/bin-linux', 'bins/bin-windows', 'webui/mock', 'data']) {
    await mkdir(join(directory, name), { recursive: true });
  }
  for (const name of ['bilistream', 'bilistream-tauri']) {
    await writeFile(join(directory, 'bins/bin-linux', name), 'synthetic executable\n');
    await writeFile(join(directory, 'bins/bin-windows', `${name}.exe`), 'synthetic executable\n');
  }
  await writeFile(join(directory, 'bins/bin-windows/WebView2Loader.dll'), 'synthetic library\n');
  for (const name of ['config.json', 'data/private.db', 'docs/private-note.md', 'docs/images/private-screen.png', 'webui/mock/private.mjs']) {
    await writeFile(join(directory, name), 'synthetic private sentinel');
  }
  const release = join(directory, root);
  await mkdir(join(release, 'bilistream_linux'), { recursive: true });
  await writeFile(join(release, 'bilistream_linux/private.txt'), 'stale file');
  execFileSync('zip', ['-q', join(release, 'bilistream_windows.zip'), 'config.json'], { cwd: directory });
  execFileSync('bash', [join(scripts, 'package-release.sh')], { cwd: directory, env: { PATH:process.env.PATH, TAG:tag }, stdio: 'pipe', timeout: 30_000 });
  execFileSync('sha256sum', ['-c', 'SHA256SUMS'], { cwd: release, stdio: 'pipe' });
  for (const [archive, prefix, command, args] of [
    ['bilistream_linux.tar.gz', 'bilistream_linux', 'tar', ['-tzf']],
    ['bilistream_windows.zip', 'bilistream_windows', 'unzip', ['-Z1']],
  ]) {
    const names = execFileSync(command, [...args, join(release, archive)], { encoding: 'utf8' }).trim().split('\n');
    for (const name of ['README.md', 'docs/first-run.md', 'webui/dist/js/notify.js', 'webui/public-dist/js/main.js']) {
      assert.ok(names.includes(`${prefix}/${name}`), `${archive}: missing ${name}`);
    }
    assert.equal(names.some(name => /(?:private|\/mock\/|\/data\/|config\.json|\.trellis|data-and-upgrades)/.test(name)), false, archive);
    const extraction = join(directory, prefix);
    await mkdir(extraction);
    if (command === 'tar') execFileSync('tar', ['-xzf', join(release, archive), '-C', extraction]);
    else execFileSync('unzip', ['-q', join(release, archive), '-d', extraction]);
    for (const binary of ['bilistream', 'bilistream-tauri']) {
      if (command === 'tar') await access(join(extraction, prefix, binary), constants.X_OK);
      else await access(join(extraction, prefix, `${binary}.exe`));
    }
    if (command === 'unzip') await access(join(extraction, prefix, 'WebView2Loader.dll'));
    for (const name of ['docs/advanced-settings.md', 'docs/advanced-settings.zh_CN.md']) {
      const content = await readFile(join(extraction, prefix, name), 'utf8');
      assert.doesNotMatch(content, /\]\(\.\.\/plugin-packs\//);
    }
  }
});
