// The 统计 chunk is a lazy module whose helpers live in their own pure
// modules. A helper that is called but never imported throws a ReferenceError
// inside a renderer, and because that throw happens inside a promise callback
// it is swallowed by the round's allSettled: the panel just keeps the static
// `正在加载…` placeholder forever with no error anywhere. This test makes that
// class of mistake impossible to ship: every helper a renderer calls must be
// imported from the module that exports it.
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

const SRC = new URL('../src/js/', import.meta.url);
const read = name => readFileSync(fileURLToPath(new URL(name, SRC)), 'utf8');

// The pure modules analytics.js is allowed to depend on.
const HELPERS = ['analytics-format.js', 'analytics-strip.js', 'analytics-history.js', 'analytics-events.js', 'analytics-share.js', 'analytics-calendar.js'];

/** Names a module exports, whatever the export syntax. */
function exportsOf(source) {
  const names = new Set();
  for (const m of source.matchAll(/export\s+(?:async\s+)?function\s+([A-Za-z_$][\w$]*)/g)) names.add(m[1]);
  for (const m of source.matchAll(/export\s+(?:const|let|var|class)\s+([A-Za-z_$][\w$]*)/g)) names.add(m[1]);
  for (const m of source.matchAll(/export\s*\{([^}]*)\}/g)) {
    for (const part of m[1].split(',')) {
      const name = part.trim().split(/\s+as\s+/).pop()?.trim();
      if (name && /^[A-Za-z_$][\w$]*$/.test(name)) names.add(name);
    }
  }
  return names;
}

/** Local names the file imports, keyed by the module they come from. */
function importsOf(source) {
  const byModule = new Map();
  const all = new Set();
  const original = new Set();
  for (const m of source.matchAll(/import\s*(?:[\w$]+\s*,\s*)?\{([^}]*)\}\s*from\s*['"]\.\/([\w.-]+)['"]/g)) {
    const module = m[2];
    if (!byModule.has(module)) byModule.set(module, new Map());
    for (const part of m[1].split(',')) {
      const [named, alias] = part.trim().split(/\s+as\s+/);
      const exported = (named || '').trim();
      const local = (alias || named || '').trim();
      if (local && /^[A-Za-z_$][\w$]*$/.test(local)) {
        byModule.get(module).set(local, exported);
        all.add(local);
        original.add(exported);
      }
    }
  }
  return { byModule, all, original };
}

const source = read('analytics.js');
// Import statements themselves mention every name, so drop them before asking
// whether a name is used by the body.
const body = source.replace(/import[^;]*?from\s*['"][^'"]*['"];?/g, '');
const imported = importsOf(source);

/** Names the file declares itself; a local function is not a missing import. */
function declaredIn(source) {
  const names = new Set();
  for (const m of source.matchAll(/(?:^|\n)\s*(?:export\s+)?(?:async\s+)?function\s+([A-Za-z_$][\w$]*)/g)) names.add(m[1]);
  for (const m of source.matchAll(/\b(?:const|let|var)\s+([A-Za-z_$][\w$]*)/g)) names.add(m[1]);
  for (const m of source.matchAll(/(?:^|\n)\s*(?:export\s+)?class\s+([A-Za-z_$][\w$]*)/g)) names.add(m[1]);
  return names;
}

const declared = declaredIn(body);

test('analytics.js imports every helper it calls', () => {
  const missing = [];
  for (const module of HELPERS) {
    for (const name of exportsOf(read(module))) {
      // A bare call site, not a property access (obj.helper()) and not a
      // local declaration of the same name.
      const called = new RegExp(`(?<![.\\w$])${name}\\s*\\(`).test(body);
      if (called && !imported.all.has(name) && !declared.has(name)) missing.push(`${name}() — exported by ${module}`);
    }
  }
  assert.deepEqual(missing, [], `analytics.js calls helpers it never imported:\n  ${missing.join('\n  ')}`);
});

test('analytics.js imports nothing it cannot name', () => {
  // Guards the other direction of a rename: an import of a module that does
  // not export the name would be a build-time error, but a name imported from
  // the wrong module silently shadows the right one.
  const wrong = [];
  for (const [module, locals] of imported.byModule) {
    if (!HELPERS.includes(module)) continue;
    const exported = exportsOf(read(module));
    for (const [local, named] of locals) {
      if (!exported.has(named)) wrong.push(`${named} (as ${local}) is not exported by ${module}`);
    }
  }
  assert.deepEqual(wrong, [], `analytics.js imports names from the wrong module:\n  ${wrong.join('\n  ')}`);
});
