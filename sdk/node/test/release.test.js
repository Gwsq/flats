'use strict';
// Files are let go when they should be. Deleting the directory proves it on
// Windows, which refuses to delete a file in use; elsewhere `closed` and the
// directory lock do.

const { test, describe } = require('node:test');
const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const flats = require('..');

const SCHEMA = 'CREATE COLLECTION docs (id TEXT PRIMARY KEY, vector VECTOR(2)) WITH (capacity = 1000);';
const ROWS = Array.from({ length: 50 }, (_, i) => ({ id: `d${i}`, vector: [i, 1] }));
const tmpdir = () => fs.mkdtempSync(path.join(os.tmpdir(), 'flats-release-'));

describe('release', () => {
  test('an iterator that fails lets go of its files', () => {
    const dir = tmpdir();
    const db = new flats.Database(path.join(dir, 'db'));
    db.execute(SCHEMA);
    db.insert('docs', ROWS);
    const it = db.iterate('SELECT id FROM docs;', [], { chunkRows: 1 });
    it.next();
    db.interrupt();
    assert.throws(() => [...it], flats.InterruptedError);
    assert.equal(it.closed, true);
    assert.equal(it.next().done, true);
    db.close();
    fs.rmSync(dir, { recursive: true });
  });

  test('an async iterator that fails lets go of its files', async () => {
    const dir = tmpdir();
    const db = await flats.open(path.join(dir, 'db'));
    await db.execute(SCHEMA);
    await db.insert('docs', ROWS);
    const it = await db.query('SELECT id FROM docs;', [], { chunkRows: 1 });
    await it.next();
    db.interrupt();
    await assert.rejects(async () => {
      for await (const _ of it);
    }, flats.InterruptedError);
    assert.equal(it.closed, true);
    await db.close();
    fs.rmSync(dir, { recursive: true });
  });

  test('the garbage collector closes a database nobody closed', () => {
    const dir = tmpdir();
    const script = `
      const flats = require(${JSON.stringify(path.resolve(__dirname, '..'))});
      const dir = ${JSON.stringify(path.join(dir, 'db'))};
      (() => { new flats.Database(dir).execute(${JSON.stringify(SCHEMA)}); })();
      let tries = 0;
      (function again() {
        gc();
        try {
          new flats.Database(dir).close(); // refused while the first one lives
          require('fs').rmSync(dir, { recursive: true });
        } catch (e) {
          if (++tries === 100) throw e;
          setTimeout(again, 20);
        }
      })();`;
    const child = spawnSync(process.execPath, ['--expose-gc', '-e', script], { encoding: 'utf8' });
    assert.equal(child.status, 0, child.stderr);
    fs.rmSync(dir, { recursive: true });
  });
});
