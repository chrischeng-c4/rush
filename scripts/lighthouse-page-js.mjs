// The JavaScript that official Lighthouse 13.9.1 runs in a page (027 section 7.5), recorded
// from its own functions, as JSON on stdout. Starts no Chrome.
//
//   LIGHTHOUSE_DIR=<prefix>/node_modules/lighthouse node scripts/lighthouse-page-js.mjs
//
// `wrapper` and `preamble` go around every program; `<EXPRESSION>` and `<ID>` are places.
import fs from 'node:fs';
import path from 'node:path';
import {pathToFileURL} from 'node:url';

const root = process.env.LIGHTHOUSE_DIR;
if (!root) throw new Error('set LIGHTHOUSE_DIR to the official package');
const {version} = JSON.parse(fs.readFileSync(path.join(root, 'package.json'), 'utf8'));
if (version !== '13.9.1') throw new Error(`Lighthouse must be 13.9.1, but it is ${version}`);
const load = file => import(pathToFileURL(path.join(root, 'core', file)).href);

const {ExecutionContext} = await load('gather/driver/execution-context.js');
const {pageFunctions} = await load('lib/page-functions.js');
const {getDevicePixelRatio} = await load('gather/driver/environment.js');
const {checkTimeSinceLastLongTaskInPage} = await load('gather/driver/wait-for-condition.js');
const prepare = await load('gather/driver/prepare.js');
const gatherer = async name => (await load(`gather/gatherers/${name}.js`)).default;

/** What a function sends to Chrome; `answer` gives the results. */
async function record(run, answer = () => ({})) {
  const sent = [];
  const session = {
    on() {}, off() {}, once() {},
    hasNextProtocolTimeout: () => false, getNextProtocolTimeout: () => 0, setNextProtocolTimeout() {},
    async sendCommand(method, params) {
      sent.push({method, params});
      if (method === 'Page.getFrameTree') return {frameTree: {frame: {id: 'F'}}};
      if (method === 'Page.createIsolatedWorld') return {executionContextId: 1};
      if (method === 'Runtime.evaluate') return {result: {value: answer(params)}};
      return answer({method, ...params});
    },
    async sendCommandAndIgnore(method, params) {
      await this.sendCommand(method, params);
    },
  };
  const executionContext = new ExecutionContext(session);
  await run({executionContext, defaultSession: session, session});
  return sent;
}

const {expression: marked} = (await record(d => d.executionContext.evaluateAsync('<EXPRESSION>')))[0].params;
const wrapper = marked.replace(/(UniqueIdentifier =\s+)undefined/, '$1<ID>');
if (wrapper === marked || wrapper.split('<EXPRESSION>').length !== 2) throw new Error('unknown wrapper');
const [before, after] = marked.split('<EXPRESSION>');

/** The programs of a function, without the wrapper. */
async function programs(run, answer) {
  return (await record(run, answer)).filter(({method}) => method === 'Runtime.evaluate').map(({params}) => {
    const text = params.expression.replace(/(UniqueIdentifier =\s+)1;/, '$1undefined;');
    if (!text.startsWith(before) || !text.endsWith(after)) throw new Error('unknown program');
    return text.slice(before.length, text.length - after.length);
  });
}
const one = async (run, answer) => {
  const all = await programs(run, answer);
  if (all.length !== 1) throw new Error(`${all.length} programs`);
  return all[0];
};
const evaluate = (fn, args = []) =>
  one(d => d.executionContext.evaluate(fn, {args, useIsolation: true}));

// The settings make the preparation run all that a page needs before it loads.
const CPU = 987654321;
const prepared = await record(driver => prepare.prepareTargetForNavigationMode(driver, {
  disableStorageReset: true, throttlingMethod: 'simulate', emulatedUserAgent: false,
  throttling: {cpuSlowdownMultiplier: CPU}, screenEmulation: {disabled: true},
}, 'http://a/'));
const [natives, idle, ...others] = prepared
  .filter(({method}) => method === 'Page.addScriptToEvaluateOnNewDocument').map(({params}) => params.source);
if (others.length || idle.split(CPU).length !== 2) throw new Error('unknown preparation');

const LinkElements = await gatherer('link-elements');
const AnchorElements = await gatherer('anchor-elements');
const MetaElements = await gatherer('meta-elements');
const Stacks = await gatherer('stacks');
const FullPageScreenshot = await gatherer('full-page-screenshot');
const settings = {screenEmulation: {disabled: true, width: 1, height: 1}, formFactor: 'mobile'};
const sizes = {
  cssContentSize: {height: 1}, cssLayoutViewport: {clientWidth: 1, clientHeight: 1},
  cssVisualViewport: {clientWidth: 1, clientHeight: 1}, width: 1, height: 1,
};
const networkMonitor = {on() {}, off() {}, isCriticalIdle: () => true};
const [metrics, frames, nodes, isolated, ...rest] = await programs(driver =>
  new FullPageScreenshot().getArtifact({driver: {...driver, networkMonitor}, settings}), () => sizes);
if (rest.length || nodes !== isolated) throw new Error('unknown screenshot');

const Doctype = await gatherer('dobetterweb/doctype');
const Inputs = await gatherer('inputs');
const IFrameElements = await gatherer('iframe-elements');
const ViewportDimensions = await gatherer('viewport-dimensions');
const CSSUsage = await gatherer('css-usage');
const ImageElements = await gatherer('image-elements');
const inPage = (Gatherer, answer) => one(driver => new Gatherer().getArtifact({driver}), answer);
// One image that needs no CSS rules and one whose size only the page can tell.
const image = {
  src: 'URL', srcset: 'URL 1x', isPicture: false, isCss: false, isInShadowDOM: true,
  computedStyles: {position: 'static'}, displayedWidth: 1, displayedHeight: 1,
  node: {boundingRect: {width: 1, height: 1}},
};
const [images, naturalSizes, ...more] = await programs(
  driver => new ImageElements().getArtifact({driver: {...driver, defaultSession: {
    ...driver.defaultSession, setNextProtocolTimeout() {},
  }}}),
  params => (params.expression?.includes('determineNaturalSizes(["URL"]') ? [] : [image]));
if (more.length || naturalSizes.split('(["URL"],250)').length !== 2) throw new Error('unknown images');

process.stdout.write(JSON.stringify({
  wrapper,
  onNewDocument: {natives, idle: idle.replace(CPU, '<CPU>')},
  programs: {
    benchmark: await evaluate(pageFunctions.computeBenchmarkIndex),
    pixelRatio: await one(d => getDevicePixelRatio(d.executionContext), () => 1),
    segmenter: await evaluate(pageFunctions.truncate, ['aaa', 2]),
    longTask: await evaluate(checkTimeSinceLastLongTaskInPage),
    links: await one(driver => LinkElements.getLinkElementsInDOM({driver})),
    anchors: await one(driver => new AnchorElements().getArtifact({driver}), () => []),
    metas: await one(driver => new MetaElements().getArtifact({driver})),
    stacks: await one(d => Stacks.collectStacks(d.executionContext), () => []),
    metrics,
    frames,
    nodes,
    doctype: await inPage(Doctype),
    inputs: await inPage(Inputs),
    iframes: await inPage(IFrameElements),
    viewport: await inPage(ViewportDimensions, () => ({})),
    reflow: (await programs(driver => new CSSUsage().getArtifact({driver}),
      () => ({ruleUsage: []})))[0],
    images,
    naturalSizes,
  },
}));
