import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtemp, mkdir, writeFile, rm } from 'node:fs/promises';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { fileURLToPath } from 'node:url';
import { readFile } from 'node:fs/promises';
import { generateAssets, checkOutputs, validatePublicModules, validateRuntimeImports, validateAdminModules } from '../build.mjs';

// All bundle assertions inspect the same immutable source snapshot.
let generated;
const assets = () => generated ??= generateAssets();

test('public bundle cannot silently import admin-only or third-party modules', () => {
  validatePublicModules([
    'public-src/js/main.js',
    'src/js/status-cards.js',
    'src/js/stream-model.js',
    'src/js/on-air.js',
    'src/js/stream-card.js',
    'src/js/stream-layout.js',
  ]);
  for (const name of ['src/js/api.js', 'src/js/settings.js', 'src/js/overview.js', 'src/js/state.js', 'node_modules/example/index.js']) {
    assert.throws(() => validatePublicModules(['public-src/js/main.js', name]), /non-public module/);
  }
});

test('generated-file checking catches modified, missing and obsolete assets', async () => {
  const root = await mkdtemp(join(tmpdir(), 'bilistream-build-check-'));
  try {
    await mkdir(join(root, 'dist/js'), { recursive: true });
    await writeFile(join(root, 'dist/js/main.js'), 'old');
    await writeFile(join(root, 'dist/js/obsolete.js'), 'old module');
    const outputs = new Map([['dist/js/main.js', Buffer.from('new')], ['public-dist/index.html', Buffer.from('page')]]);
    assert.deepEqual(await checkOutputs(root, outputs), ['dist/js/main.js', 'dist/js/obsolete.js', 'public-dist/index.html']);
    await writeFile(join(root, 'dist/js/main.js'), 'new');
    await rm(join(root, 'dist/js/obsolete.js'));
    await mkdir(join(root, 'public-dist'));
    await writeFile(join(root, 'public-dist/index.html'), 'page');
    assert.deepEqual(await checkOutputs(root, outputs), []);
  } finally { await rm(root, { recursive: true, force: true }); }
});

test('committed bundles match the pinned build and contain only runtime assets', async () => {
  const { outputs } = await assets();
  assert.deepEqual(await checkOutputs(fileURLToPath(new URL('..', import.meta.url)), outputs), []);
  assert.deepEqual([...outputs.keys()].filter(name => name.endsWith('.js')).sort(), [
    'dist/js/analytics.js', 'dist/js/main.js', 'dist/js/notify.js', 'dist/js/shared.js', 'dist/js/theme.js', 'public-dist/js/main.js',
  ]);
});

const lazy = { kind: 'dynamic-import', path: 'dist/js/analytics.js' };
const notify = { kind: 'dynamic-import', path: 'dist/js/notify.js' };
const shared = { kind: 'import-statement', path: 'dist/js/shared.js' };
const adminGraph = () => ({
  'dist/js/main.js': { imports: [lazy, notify, shared] },
  'dist/js/analytics.js': { imports: [] },
  'dist/js/notify.js': { imports: [shared] },
  'dist/js/shared.js': { imports: [] },
});
test('only two lazy views and their exact shared service graph are allowed', () => {
  validateRuntimeImports('dist', adminGraph());
  validateRuntimeImports('public-dist', { 'public-dist/js/main.js': { imports: [] } });
  const fails = (destination, outputs) => assert.throws(() => validateRuntimeImports(destination, outputs), /runtime JavaScript imports|Unexpected page bundle outputs/);
  for (const view of ['analytics', 'notify']) {
    const graph = adminGraph();
    graph['dist/js/main.js'].imports = graph['dist/js/main.js'].imports.map(edge => edge.path === `dist/js/${view}.js` ? { ...edge, kind: 'import-statement' } : edge);
    fails('dist', graph);
  }
  const extra = adminGraph(); extra['dist/js/extra.js'] = { imports: [] }; fails('dist', extra);
  const external = adminGraph(); external['dist/js/notify.js'].imports.push({ kind: 'dynamic-import', path: 'https://cdn.example/x.js' }); fails('dist', external);
  const cycle = adminGraph(); cycle['dist/js/shared.js'].imports.push({ kind: 'import-statement', path: 'dist/js/main.js' }); fails('dist', cycle);
  const missing = adminGraph(); delete missing['dist/js/shared.js']; fails('dist', missing);
  // the public page may not lazy-load anything, not even analytics.js
  fails('public-dist', { 'public-dist/js/main.js': { imports: [{ kind: 'dynamic-import', path: 'public-dist/js/analytics.js' }] }, 'public-dist/js/analytics.js': { imports: [] } });
});

test('a real build with any other runtime import still fails', async () => {
  const { build } = await import('esbuild');
  const root = await mkdtemp(join(tmpdir(), 'bilistream-build-guard-'));
  try {
    await writeFile(join(root, 'main.js'), "import('./analytics.js'); import('./extra.js');");
    await writeFile(join(root, 'analytics.js'), 'export const a = 1;');
    await writeFile(join(root, 'extra.js'), 'export const b = 2;');
    const result = await build({ absWorkingDir: root, entryPoints: { main: 'main.js' }, outdir: 'dist/js', splitting: true, bundle: true, format: 'esm', entryNames: '[name]', chunkNames: '[name]', write: false, metafile: true, logLevel: 'silent' });
    assert.throws(() => validateRuntimeImports('dist', result.metafile.outputs), /runtime JavaScript imports: dist\/js\/main.js.*dist\/js\/extra.js/);
  } finally { await rm(root, { recursive: true, force: true }); }
});

test('uPlot lives only in the lazy chunk, and the public page never references it', async () => {
  const { outputs } = await assets();
  const text = name => Buffer.from(outputs.get(name)).toString('utf8');
  const main = text('dist/js/main.js');
  const chunk = text('dist/js/analytics.js');
  assert.match(chunk, /u-over/, 'uPlot is bundled into analytics.js');
  assert.match(chunk, /MIT/, 'uPlot licence comment kept (legalComments: eof)');
  assert.doesNotMatch(main, /u-over|u-cursor-pt|uPlot/, 'main.js carries no uPlot code');
  assert.equal((main.match(/import\(/g) || []).length, 2);
  assert.match(main, /import\("\.\/analytics\.js"\)/, 'relative import, no hash, same /_assets/<version>/ prefix');
  assert.match(main, /import\("\.\/notify\.js"\)/);
  for (const name of [...outputs.keys()].filter(n => n.startsWith('public-dist/') && /\.(js|html|css)$/.test(n))) {
    assert.doesNotMatch(text(name), /analytics/i, `${name} must not reference the 统计 chunk`);
  }
  const lock = JSON.parse(await readFile(new URL('../package-lock.json', import.meta.url), 'utf8'));
  assert.equal(lock.packages['node_modules/uplot'].version, '1.6.32');
  assert.equal(JSON.parse(await readFile(new URL('../package.json', import.meta.url), 'utf8')).dependencies.uplot, '1.6.32');
});

test('actual bundle inputs keep notification settings lazy and authenticated services singletons', async () => {
  const { metafiles } = await assets();
  const outputs = metafiles.get('dist').outputs;
  validateAdminModules(outputs);
  const lazyInputs = Object.keys(outputs['dist/js/notify.js'].inputs);
  for (const module of ['notify.js', 'notify-llm.js', 'notify-font-library.js', 'notify-llm-forms.js']) {
    assert.ok(lazyInputs.includes(`src/js/${module}`));
  }
  assert.ok(Object.keys(outputs['dist/js/main.js'].inputs).includes('src/js/notify-logs.js'));
  const copiedClient = structuredClone(outputs);
  copiedClient['dist/js/notify.js'].inputs['src/js/api.js'] = { bytesInOutput: 1 };
  assert.throws(() => validateAdminModules(copiedClient), /Duplicated app service/);
  const eagerPanel = structuredClone(outputs);
  eagerPanel['dist/js/main.js'].inputs['src/js/notify-llm.js'] = { bytesInOutput: 1 };
  assert.throws(() => validateAdminModules(eagerPanel), /must stay lazy/);
  const unknownShared = structuredClone(outputs);
  unknownShared['dist/js/shared.js'].inputs['src/js/new-service.js'] = { bytesInOutput: 1 };
  assert.throws(() => validateAdminModules(unknownShared), /Unexpected shared admin modules/);
});
