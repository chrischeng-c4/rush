// Record how official Lighthouse reads a command line (issue #170).
//
//   LIGHTHOUSE_DIR=<prefix>/node_modules/lighthouse node scripts/lighthouse-cli-cases.mjs
//
// It parses the flags and resolves the config with the official modules. It starts no Chrome.
// Output: tests/fixtures/lighthouse/official/cli/{cases.json,chrome-flags.json,help-pipe.txt}
// and src/lighthouse/data/audits.tsv. With `--chrome-flags` it writes only chrome-flags.json
// (issue #171).

import {execFileSync, spawnSync} from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {fileURLToPath, pathToFileURL} from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const fixtures = path.join(root, 'tests/fixtures/lighthouse');
const cases = path.join(fixtures, 'cli-cases');
const lighthouse = process.env.LIGHTHOUSE_DIR;
if (!lighthouse) throw new Error('set LIGHTHOUSE_DIR');
const load = (p) => import(pathToFileURL(path.join(lighthouse, p)).href);
const version = JSON.parse(fs.readFileSync(path.join(lighthouse, 'package.json'))).version;
if (version !== '13.9.1') throw new Error(`Lighthouse ${version}, need 13.9.1`);

async function child(args) {
  const {getFlags} = await load('cli/cli-flags.js');
  const out = (value) => {
    process.stdout.write('\n@@' + JSON.stringify(value));
    process.exit(0);
  };
  let flags;
  try {
    flags = getFlags(args, {noExitOnFailure: true});
  } catch (e) {
    out({kind: 'error', message: e.message});
  }
  for (const [flag, kind] of [['listAllAudits', 'list-all-audits'],
    ['listLocales', 'list-locales'], ['listTraceCategories', 'list-trace-categories']]) {
    if (flags[flag]) out({kind});
  }
  try {
    let config;
    if (flags.configPath) {
      flags.configPath = path.resolve(flags.configPath);
      config = JSON.parse(fs.readFileSync(flags.configPath, 'utf-8'));
    } else if (flags.preset) {
      config = (await load(`core/config/${flags.preset}-config.js`)).default;
    }
    flags.channel = 'cli';
    const {initializeConfig} = await load('core/config/config.js');
    const {resolvedConfig} = await initializeConfig('navigation', config, flags);
    const categories = {};
    for (const [id, c] of Object.entries(resolvedConfig.categories || {})) {
      categories[id] = c.auditRefs.length;
    }
    const settings = resolvedConfig.settings;
    const urls = flags._.map(String);
    const chromeFlags = [flags.chromeFlags].flat();
    out({kind: 'run', urls, chromeFlags, settings, categories,
      audits: resolvedConfig.audits.length});
  } catch (e) {
    out({kind: 'config-error', message: e.message});
  }
}

const list = [
  // The six recorded scenarios and their report settings.
  ['u'], ['u', '--throttling-method=devtools', '--preset=desktop'],
  ['u', '--chrome-flags=--headless=new', '--no-enable-error-reporting', '--quiet'],
  // Weave.
  ['u', '--output=json', '--output-path=out.json',
    '--only-categories=performance,accessibility,best-practices,seo',
    '--chrome-flags=--headless=new', '--no-enable-error-reporting', '--quiet'],
  // Positionals, unknown flags, booleans.
  ['--bogus', 'u'], ['--bogus=1', 'u'], ['u', '--bogus', 'a', 'b'], ['u', '--bogus', '--quiet'],
  ['u', '--no-bogus', 'z'], ['u', '--quiet', 'false'], ['u', '--quiet', 'x'], ['u', '--no-quiet'],
  ['u', '--quiet=false'], ['u', '--quiet=yes'], ['u', '--save-assets=1'], ['u', '--verbose', '--quiet'],
  ['u', '--', '--quiet'], ['u', '-'], ['u', '-q'], ['u', '-x', 'y'], ['u', '--Quiet'],
  ['u', '--view', 'true'], ['a', 'b'], ['123'],
  // Arrays.
  ['--only-categories', 'seo', 'u'], ['u', '--only-categories', 'seo', 'accessibility'],
  ['u', '--only-categories', 'seo,accessibility', '--only-categories=performance'],
  ['u', '--onlyCategories=seo'], ['u', '--only-categories=seo,pwa'],
  ['u', '--only-categories'], ['u', '--only-categories='],
  ['u', '--only-audits'], ['u', '--only-audits=is-on-https'],
  ['u', '--only-audits=document-title,image-alt'], ['u', '--only-audits=focus-traps'],
  ['u', '--only-audits=nope'], ['u', '--only-audits=is-on-https', '--only-categories=seo'],
  ['u', '--skip-audits', 'is-on-https', 'redirects-http'],
  ['u', '--skip-audits=is-on-https', '--only-audits=is-on-https'],
  ['u', '--only-categories=seo', '--skip-audits=http-status-code,robots-txt,is-crawlable,' +
    'document-title,meta-description,link-text,crawlable-anchors,hreflang,canonical,image-alt'],
  ['u', '--only-categories=agentic-browsing'],
  ['u', '--plugins=a,b'],
  // Output.
  ['u', '--output', 'json', 'html'], ['u', '--output=json,csv'], ['u', '--output=json', '--output', 'csv'],
  ['u', '--output'], ['u', '--output=xml'], ['u', '--output-path'], ['u', '--output-path=/nonexistent/x'],
  ['u', '--output-path=a', '--output-path=b'], ['u', '--output-path=stdout'],
  ['u', '--output-path=/nonexistent/x', '--output=xml'],
  ['a', 'b', '-G'], ['a', 'b', '--output-path=x'], ['a', 'b', '--output-path=.'],
  // Choices.
  ['u', '--preset=x'], ['u', '--preset'], ['--preset=x'], ['u', '--preset=x', '--output=xml'],
  ['u', '--form-factor=tv'], ['u', '--throttling-method=x'],
  ['u', '--preset=y', '--throttling-method=z', '--form-factor=x'],
  ['--form-factor=x', '--preset=y'],
  // Presets and config.
  ['u', '--preset=perf'], ['u', '--preset=desktop'], ['u', '--preset=experimental'],
  ['u', '--preset=perf', '--throttling-method=simulate'],
  ['u', '--preset=experimental', '--only-categories=best-practices'],
  ['u', '--config-path=desktop.json'], ['u', '--config-path=desktop.json', '--preset=perf'],
  ['u', '--config-path=desktop.json', '--only-categories=seo'],
  ['u', '--config-path=bad-extends.json'], ['u', '--config-path'],
  ['--cli-flags-path=flags.json', 'u'],
  ['--cli-flags-path=flags.json', 'u', '--only-categories=accessibility', '--no-quiet'],
  // Settings.
  ['u', '--form-factor=desktop'], ['u', '--screenEmulation.mobile=false', '--form-factor', 'desktop'],
  ['u', '--screenEmulation.mobile=false'],
  ['u', '--screenEmulation.width=360', '--screenEmulation.height', '640', '--screenEmulation.deviceScaleFactor=2'],
  ['u', '--screen-emulation.disabled'], ['u', '--screenEmulation.disabled', 'false'],
  ['u', '--screenEmulation.foo=1'], ['u', '--screenEmulation=1'], ['u', '--screenEmulation.width=abc'],
  ['u', '--screenEmulation.mobile=1'],
  ['u', '--throttling.rttMs=10', '--throttling.cpuSlowdownMultiplier', '2'],
  ['u', '--preset=desktop', '--throttling.rttMs=10'], ['u', '--throttling.rttMs=a'],
  ['u', '--throttling.rttMs'], ['u', '--throttling=1'], ['u', '--throttling.foo=1'],
  ['u', '--throttling-method=provided'],
  ['u', '--emulatedUserAgent=ua'], ['u', '--emulatedUserAgent'], ['u', '--no-emulated-user-agent'],
  ['u', '--emulatedUserAgent=false'], ['u', '--emulatedUserAgent=a', '--emulatedUserAgent=b'],
  ['u', '--max-wait-for-load=5'], ['u', '--max-wait-for-load'], ['u', '--max-wait-for-load', '-5'],
  ['u', '--locale=zh-TW'], ['u', '--locale=zh-tw'], ['u', '--locale=es-MX'], ['u', '--locale=fr-CA'],
  ['u', '--locale=xx'], ['u', '--locale'], ['u', '--locale=a', '--locale=b'],
  ['u', '--blocked-url-patterns', 'a', 'b'], ['u', '--disable-storage-reset'],
  ['u', '--disableFullPageScreenshot'], ['u', '--ignore-status-code'],
  ['u', '--additional-trace-categories=a,b'],
  ['u', '--extra-headers={"a":"b"}'], ['u', '--extra-headers=headers.json'],
  ['u', '--extra-headers=nofile'], ['u', '--extra-headers'],
  ['u', '--channel=x'],
  // Chrome flags.
  ['u', '--chrome-flags=--a', '--chrome-flags=--b c'], ['u', '--chrome-flags', '--headless'],
  ['u', '--chrome-flags="--headless=new"'],
  // Modes and URL sources.
  ['u', '-G'], ['u', '-G', 'dir'], ['-G', 'u'], ['u', '-GA'], ['u', '-A=x'], ['u', '-Gd'],
  ['u', '-G=1'], ['u', '--gather-mode=d'], ['u', '-A', '-'], ['u', '--gather-mode', '--quiet'],
  ['-A'], ['-A', '-G'], [], ['--url-file=urls.txt'], ['--url-file=nofile'], ['u', '--url-file'],
  ['u', '--url-file=nofile', '--output=xml'],
  ['u', '--precomputed-lantern-data-path=x'], ['u', '--fail-fast'],
  // Flags given twice.
  ...[['--max-wait-for-load=1', '--max-wait-for-load=2'],
    ['--form-factor=desktop', '--form-factor=desktop'],
    ['--form-factor=mobile', '--form-factor=desktop'],
    ['--throttling-method=devtools', '--throttling-method=provided'],
    ['--throttling.rttMs=1', '--throttling.rttMs=2'],
    ['--screenEmulation.width=1', '--screenEmulation.width=2'],
    ['--screenEmulation.disabled', '--screenEmulation.disabled'],
    ['--screenEmulation.mobile=true', '--screenEmulation.mobile=false'],
    ['--additional-trace-categories=a', '--additional-trace-categories=b'],
    ['--port=0', '--port=0'], ['--hostname=localhost', '--hostname=localhost'],
    ['-A=x', '-A=y'], ['-G', '-G'], ['--extra-headers={}', '--extra-headers={}'],
    ['--precomputed-lantern-data-path=a', '--precomputed-lantern-data-path=b'],
    ['--lantern-data-output-path=a', '--lantern-data-output-path=b'],
    ['--channel=a', '--channel=b'], ['--url-file=urls.txt', '--url-file=urls.txt'],
  ].map((args) => ['u', ...args]),
  // Signs, short groups, negated flags.
  ...['--max-wait-for-load=+5', '--port=+0', '--screenEmulation.width=+5', '-GA=x',
    '--no-only-categories', '--no-only-audits', '--no-skip-audits', '--no-output',
    '--no-blocked-url-patterns', '--no-max-wait-for-load', '--no-port', '--no-config-path',
    '--no-preset', '--no-form-factor', '--no-throttling-method', '--no-output-path',
    '--no-locale', '--no-screenEmulation', '--no-throttling', '--no-extra-headers',
    '--no-url-file', '--no-gather-mode', '--no-additional-trace-categories',
    '--config-path=null-settings.json'].map((arg) => ['u', arg]),
  // Help, version, lists.
  ['--help'], ['u', '--help'], ['--help', '--output=xml'], ['--preset=x', '--help'], ['help'],
  ['u', 'help'], ['--version'], ['--version', '--preset=x'], ['--help', '--version'],
  ['--list-all-audits'], ['--list-locales'], ['--list-trace-categories'],
  ['--list-locales', '--list-all-audits'], ['--list-trace-categories', '--list-locales'],
];

// The values of `--chrome-flags`, each case one command line.
const chromeFlagCases = [
  [], [''], ['--headless'], ['--headless=new'], ['--headless', '--host-resolver-rules=MAP a.test 127.0.0.1'],
  ['--headless', "--host-resolver-rules='MAP a.test 127.0.0.1'"],
  ['--headless --no-sandbox'], ['"--headless --no-sandbox"'], ["'--headless --no-sandbox'"],
  [' "--headless" '], ["--user-agent='My Agent' --headless"], ['--user-agent="My Agent"'],
  ['--user-agent "My Agent"'], ["--user-agent='a \"b\" c'"], ["'--user-agent=My Agent' --a"],
  ['--a   --b'], ['--a\t--b'], ['--a x y'], ['--a --b x'], ['--a=x=y'], ['--a='], ['--a=""'],
  ['--a="'], ['--a x', '--b y'], ['x --a'], ['headless'], ['-'], ['--'], ['--a -- --b'], ['---'], ['---=x'],
  ['---a'], ['--=a'], ['-5 --a'], ['--a -5'], ['--a -.5'], ['--a --b=1'],
  // Repeated.
  ['--a --a'], ['--a', '--a', '--a'], ['--a=1 --a=2'], ['--a=x', '--a'], ['--a', '--a=x'],
  ['--enable-features=A'], ['--enable-features=A,B', '--enable-features=C'], ['--enable-features'],
  ['--disable-features=A', '--disable-features=B'],
  // Values that look like numbers or booleans.
  ['--a=1'], ['--a=1.0'], ['--a=1.50'], ['--a=-0'], ['--a=0x10'], ['--a=0X1F'], ['--a=010'], ['--a=0'],
  ['--a=0.5'], ['--a=.5'], ['--a=5.'], ['--a=1e3'], ['--a=1E3'], ['--a=1e-7'], ['--a=0.0000015'], ['--a=1e21'],
  ['--a=9007199254740991'], ['--a=9007199254740993'], ['--a=12345678901234567890'], ['--a=+5'],
  ['--a=true'], ['--a=false'], ['--a true'], ['--a false'], ['--no-sandbox'], ['--no-a --a'],
  ['--window-size=1350,940'], ['--camelCase=1 --kebab-case=2'], ['--headless=false'],
  ['--_=x --a'], ['--a=1 --b=2 --a=3'], ['--lang=\u4e2d\u6587'],
  // `.` of a regular expression ends at a line break.
  ['--headless\n--no-sandbox'], ['--a\nb=c x'], ['--a=x\ny'], ["'--a\n--b'"], ['--\na'], ['---\n'],
];

async function chromeFlags() {
  const {parseChromeFlags} = await load('cli/run.js');
  // As `cli/bin.js` calls it.
  const records = chromeFlagCases.map((values) => ({values, flags:
    parseChromeFlags([...(values.length ? values : ['']), '--enable-features=DevToolsWebMCPSupport'])}));
  fs.writeFileSync(path.join(fixtures, 'official/cli/chrome-flags.json'),
    '[\n' + records.map((r) => JSON.stringify(r)).join(',\n') + '\n]\n');
}

async function main() {
  await chromeFlags();
  const home = fs.mkdtempSync(path.join(os.tmpdir(), 'lh-cases-'));
  const env = {PATH: process.env.PATH, HOME: home, LIGHTHOUSE_DIR: lighthouse};
  const records = list.map((args) => {
    const run = spawnSync(process.execPath, [fileURLToPath(import.meta.url), '--child',
      JSON.stringify(args)], {cwd: cases, env, encoding: 'utf-8'});
    const mark = run.stdout.lastIndexOf('\n@@');
    if (mark >= 0) return {args, ...JSON.parse(run.stdout.slice(mark + 3))};
    const text = run.stdout;
    if (run.status !== 0) throw new Error(`${args}: ${run.status} ${run.stderr}`);
    if (text === `${version}\n`) return {args, kind: 'version'};
    if (text.startsWith('lighthouse <url>')) return {args, kind: 'help'};
    throw new Error(`${args}: unexpected output ${text.slice(0, 200)}`);
  });
  // Some messages of Node name the directory of the package or of this repository.
  const portable = (text) => text.replaceAll(pathToFileURL(lighthouse).href, 'lighthouse:')
    .replaceAll(lighthouse, 'lighthouse:').replaceAll(root, 'rush:');
  fs.writeFileSync(path.join(fixtures, 'official/cli/cases.json'),
    '[\n' + records.map((r) => portable(JSON.stringify(r))).join(',\n') + '\n]\n');
  const help = execFileSync(process.execPath, [path.join(lighthouse, 'cli/index.js'), '--help'],
    {cwd: cases, env, encoding: 'utf-8'});
  fs.writeFileSync(path.join(fixtures, 'official/cli/help-pipe.txt'), help);

  // category, audit id, manual (1 or 0) and the place of the audit in the config, which is
  // its place in a report. This is the default config plus `experimental`.
  const {initializeConfig} = await load('core/config/config.js');
  const experimental = (await load('core/config/experimental-config.js')).default;
  const {resolvedConfig} = await initializeConfig('navigation', experimental, {});
  const meta = new Map(resolvedConfig.audits.map((a) => [a.implementation.meta.id,
    a.implementation.meta]));
  const order = [...meta.keys()];
  const rows = [];
  for (const [category, c] of Object.entries(resolvedConfig.categories)) {
    for (const ref of c.auditRefs) {
      const manual = meta.get(ref.id).scoreDisplayMode === 'manual' ? 1 : 0;
      rows.push(`${category}\t${ref.id}\t${manual}\t${order.indexOf(ref.id)}`);
    }
  }
  const inCategory = new Set(rows.map((r) => r.split('\t')[1]));
  for (const id of order) if (!inCategory.has(id)) rows.push(`-\t${id}\t0\t${order.indexOf(id)}`);
  fs.mkdirSync(path.join(root, 'src/lighthouse/data'), {recursive: true});
  fs.writeFileSync(path.join(root, 'src/lighthouse/data/audits.tsv'), rows.join('\n') + '\n');
  fs.rmSync(home, {recursive: true});
}

if (process.argv[2] === '--child') await child(JSON.parse(process.argv[3]));
else if (process.argv[2] === '--chrome-flags') await chromeFlags();
else await main();
