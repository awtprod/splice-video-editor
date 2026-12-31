/* Record independent rational-rate predictions from the reference JavaScript editor.
 * Input is JSONL {name,before,op,args,ctx}; output is gzipped JSONL {name,outcome}.
 * The caller supplies an already normalized project and timeline arguments. */
const fs = require('node:fs');
const path = require('node:path');
const readline = require('node:readline');
const zlib = require('node:zlib');
const {Readable} = require('node:stream');
const {pipeline} = require('node:stream/promises');
const {startSplice} = require(path.join(__dirname, '..', '..', '..', 'tests', 'browser-harness.cjs'));
const {pageRunner} = require('./record.cjs');

async function main() {
  const [input, output] = process.argv.slice(2);
  if (!input || !output) throw Error('usage: node rational-oracle.cjs INPUT.jsonl OUTPUT.jsonl.gz');
  const temp = output + '.tmp-' + process.pid;
  const splice = await startSplice('splice-rational-oracle-');
  try {
    const context = await splice.browser.newContext({viewport: {width: 1280, height: 800}});
    await context.addInitScript(() => {
      // Existing trace IDs begin with 00000000. Generated IDs use a disjoint namespace.
      window.__oracleResetIds = () => {
        let n = 0;
        crypto.randomUUID = () => 'ffffffff-ffff-4fff-8fff-' + (++n).toString(16).padStart(12, '0');
      };
    });
    const page = await context.newPage();
    page.setDefaultTimeout(30000);
    await splice.server.open(page);
    await page.evaluate(pageRunner);
    let count = 0;
    async function* outcomes() {
      const lines = readline.createInterface({input: fs.createReadStream(input), crlfDelay: Infinity});
      try {
        for await (const line of lines) {
          if (!line) continue;
          const {name, before, op, args, ctx} = JSON.parse(line);
          if (typeof name !== 'string' || !before || typeof op !== 'string' || !args || !ctx) {
            throw Error('invalid oracle input record');
          }
          const outcome = await page.evaluate(({before, op, args, ctx}) => {
            window.__oracleResetIds();
            window.Editor.swapSequence(before);
            return window.__run(op, args, ctx).outcome;
          }, {before, op, args, ctx});
          yield JSON.stringify({name, outcome}) + '\n';
          count++;
        }
      } finally {
        lines.close();
      }
    }
    await pipeline(Readable.from(outcomes()), zlib.createGzip({level: 9, mtime: 0}), fs.createWriteStream(temp));
    fs.renameSync(temp, output);
    console.log(`wrote ${count} independent reference outcomes to ${output}`);
  } finally {
    fs.rmSync(temp, {force: true});
    await splice.stop();
  }
}

main().catch(error => { console.error(error); process.exitCode = 1; });
