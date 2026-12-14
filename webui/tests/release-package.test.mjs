import test from 'node:test';
import assert from 'node:assert/strict';
import { cp, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { execFileSync } from 'node:child_process';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const repository = fileURLToPath(new URL('../../', import.meta.url));

test('versioned release notes are used when creating and retrying a release', async () => {
  const workflow = await readFile(join(repository, '.github/workflows/release.yml'), 'utf8');
  const manifest = await readFile(join(repository, 'Cargo.toml'), 'utf8');
  const version = manifest.match(/^version = "([^"]+)"$/m)?.[1];
  assert.ok(version);
  const notes = await readFile(join(repository, `release-notes/v${version}.md`), 'utf8');
  assert.match(notes, /## Highlights/);
  assert.match(notes, /## 更新摘要/);
  assert.match(workflow, /notes_file="release-notes\/\$\{TAG\}\.md"/);
  assert.match(workflow, /gh release edit "\$TAG" --title "Bilistream \$\{TAG\}" --notes-file "\$notes_file"/);
  assert.match(workflow, /gh release create "\$TAG" --title "Bilistream \$\{TAG\}" \\\n\s+--notes-file "\$notes_file"/);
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
  const workflow = await readFile(join(repository, '.github/workflows/release.yml'), 'utf8');
  const block = workflow.match(/      - name: Package\n        run: \|\n([\s\S]*?)(?=      - name: Publish\n)/)?.[1];
  assert.ok(block, 'execute the actual release packaging step');
  const script = block.split('\n').map(line => line.replace(/^          /, '')).join('\n');
  execFileSync('bash', ['-c', script], { cwd: directory, env: { ...process.env, TAG: 'v0.0.0-test' }, stdio: 'pipe', timeout: 30_000 });
  const release = join(directory, 'release/v0.0.0-test');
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
    for (const name of ['docs/advanced-settings.md', 'docs/advanced-settings.zh_CN.md']) {
      const content = await readFile(join(extraction, prefix, name), 'utf8');
      assert.doesNotMatch(content, /\]\(\.\.\/plugin-packs\//);
    }
  }
});
