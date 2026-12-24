#!/usr/bin/env node
// Records what official Lighthouse 13.9.1 makes of artifacts, for the tests of `-A` (027
// section 7.4). No Chrome is started.
//
//   LIGHTHOUSE_DIR=<prefix>/node_modules/lighthouse node scripts/lighthouse-audit-cases.mjs
//
// Writes to tests/fixtures/lighthouse:
//   unit-cases/audits.json  one audit on made-up artifacts
//   unit-cases/dates.json   `Date.parse` of Node, with the time zone UTC
//   official/seo/           whole reports of the 9 SEO audits, from the recorded artifacts
// With `--random=<dir>`, many random artifacts and dates to <dir> instead.
import {spawnSync} from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {pathToFileURL} from 'node:url';
import zlib from 'node:zlib';

process.env.TZ = 'UTC';
const root = path.resolve(import.meta.dirname, '..');
const fixtures = path.join(root, 'tests/fixtures/lighthouse');
const lighthouse = path.resolve(process.env.LIGHTHOUSE_DIR ?? '');
const {version} = JSON.parse(fs.readFileSync(path.join(lighthouse, 'package.json'), 'utf8'));
if (version !== '13.9.1') throw new Error(`Lighthouse must be 13.9.1, but it is ${version}`);
const official = file => import(pathToFileURL(path.join(lighthouse, file)).href);
const format = await official('shared/localization/format.js');
const {Audit} = await official('core/audits/audit.js');
const {Runner} = await official('core/runner.js');

const random = process.argv.find(a => a.startsWith('--random='))?.slice('--random='.length);
const out = random ?? path.join(fixtures, 'unit-cases');
fs.mkdirSync(out, {recursive: true});
const write = (name, cases) =>
  fs.writeFileSync(path.join(out, name), `[\n${cases.map(c => JSON.stringify(c)).join(',\n')}\n]\n`);

const PAGE = 'http://example.com/a/page.html?q=1';
const URLS = {requestedUrl: PAGE, mainDocumentUrl: PAGE, finalDisplayedUrl: `${PAGE}#top`};
const sent = (requestId, url, extra = {}) => ({
  method: 'Network.requestWillBeSent',
  params: {
    requestId, documentURL: PAGE, type: 'Document', frameId: 'F', timestamp: 1,
    request: {url, method: 'GET', headers: {}, initialPriority: 'High'}, initiator: {type: 'other'}, ...extra,
  },
});
const response = (url, status = 200, headers = {}) =>
  ({url, status, headers, mimeType: 'text/html', connectionId: 1, encodedDataLength: 10});
const received = (requestId, url, status, headers) => ({
  method: 'Network.responseReceived',
  params: {requestId, type: 'Document', frameId: 'F', timestamp: 2, response: response(url, status, headers)},
});
const finished = requestId =>
  ({method: 'Network.loadingFinished', params: {requestId, timestamp: 3, encodedDataLength: 10}});
const failed = requestId =>
  ({method: 'Network.loadingFailed', params: {requestId, timestamp: 3, type: 'Document', errorText: 'net::ERR_X'}});
const load = (url = PAGE, status = 200, headers = {}) =>
  [sent('1', url), received('1', url, status, headers), finished('1')];
const node = name => ({
  lhId: `1-0-${name}`, devtoolsNodePath: '1,HTML', selector: name, snippet: `<${name}>`, nodeLabel: name,
  boundingRect: {top: 1, bottom: 2.5, left: 0, right: 4, width: 4, height: 1.5},
});

const cases = [];
const add = (audit, artifacts) =>
  cases.push({audit, artifacts: {URL: URLS, GatherContext: {gatherMode: 'navigation'}, DevtoolsLog: load(), ...artifacts}});

// http-status-code and the main resource.
for (const status of [200, 304, 399, 400, 404, 503, 599, 600]) add('http-status-code', {DevtoolsLog: load(PAGE, status)});
// The main resource is looked up without the special rules for `chrome://`.
for (const [main, url] of [['chrome://version/', 'chrome://version'], ['chrome://version/#a', 'chrome://version/'], ['chrome://chrome/version/', 'chrome://version/']]) {
  add('http-status-code', {URL: {...URLS, mainDocumentUrl: main}, DevtoolsLog: load(url)});
}
const LOGS = [
  // The last document that loaded counts.
  [...load(PAGE, 500), sent('2', PAGE), received('2', PAGE, 200, {}), finished('2')],
  [...load(PAGE, 200), sent('2', PAGE), received('2', PAGE, 500, {}), failed('2')],
  // Redirects keep the id.
  [sent('1', 'http://example.com/old'), sent('1', PAGE, {redirectResponse: response('http://example.com/old', 301)}),
    received('1', PAGE, 403, {}), finished('1')],
  [sent('1', PAGE), sent('1', 'http://example.com/new', {redirectResponse: response(PAGE, 301)}), finished('1')],
  // The events after a redirect to an invalid URL are not about the first request.
  [sent('1', PAGE), received('1', PAGE, 200, {}), sent('1', 'http://', {redirectResponse: response('http://other.test/', 301)}),
    received('1', PAGE, 200, {}), finished('1')],
  // The same id again without a redirect is ignored.
  [sent('1', PAGE), sent('1', 'http://example.com/new'), received('1', PAGE, 404, {})],
  [sent('1', PAGE), {method: 'Page.frameDetached', params: {frameId: 'F', reason: 'remove'}}],
  [sent('1', PAGE), {method: 'Page.frameDetached', params: {frameId: 'F', reason: 'swap'}}],
  [{...sent('1', PAGE), sessionId: 'S'}, {method: 'Target.detachedFromTarget', params: {sessionId: 'S'}}],
  [sent('1', 'http://[bad/'), sent('1', PAGE), received('1', PAGE, 410, {})],
  [sent('1', PAGE, {type: 'Script'}), finished('1')],
  [received('9', PAGE, 200, {}), finished('9')],
  [],
];
for (const DevtoolsLog of LOGS) add('http-status-code', {DevtoolsLog});
add('http-status-code', {URL: {finalDisplayedUrl: PAGE}});
add('http-status-code', {DevtoolsLog: undefined});
add('http-status-code', {DevtoolsLog: load('http://example.com/a/page.html?q=1'), URL: {...URLS, mainDocumentUrl: `${PAGE}#x`}});

// meta-description
for (const MetaElements of [
  [], [{name: 'description', content: 'x'}], [{name: 'description', content: ''}], [{name: 'description', content: ' \u00a0\ufeff\n'}],
  [{name: 'description', content: '\u0085'}], [{name: 'Description', content: 'x'}], [{name: 'description'}, {name: 'description', content: 'x'}],
]) add('meta-description', {MetaElements});

// link-text
const anchor = (text, extra = {}) => ({href: 'http://example.com/x', rawHref: '/x', rel: '', text, textLang: '', attributeNames: ['href'], node: node('a'), ...extra});
add('link-text', {AnchorElements: []});
add('link-text', {AnchorElements: [
  ...['click here', ' Click Here\n', 'HERE', 'click  here', 'more…', 'リンク', '여기', 'ir', 'اینجا', 'más', '\u00a0go\ufeff', '\u0085go', ''].map(t => anchor(t)),
  ...['http://example.com/', 'HTTPS://x.y/z', 'http://a b', 'http:foo', 'http://', 'ftp://x/', 'https://x.y/z\u3000w'].map(t => anchor(t)),
  anchor('here', {textLang: 'en-GB'}), anchor('here', {textLang: 'ja'}), anchor('hier', {textLang: 'de'}), anchor('here', {textLang: 'EN'}), anchor('here', {textLang: 'xx'}),
  anchor('here', {textLang: undefined}), anchor('here', {rel: 'nofollow'}), anchor('here', {rel: 'noopener nofollower'}), anchor('here', {rel: 'NOFOLLOW'}),
  anchor('here', {href: ''}), anchor('here', {href: 'JavaScript:void(0)'}), anchor('here', {href: 'mailto:a@b'}),
  anchor('here', {href: `${PAGE}#other`}), anchor('here', {href: PAGE}), anchor('here', {href: 'http://EXAMPLE.com:80/a/page.html?q=1'}), anchor('here', {href: 'nonsense'}),
]});

// crawlable-anchors
const HREFS = ['/x', '', 'javascript:void(0)', 'javascript:void(0);', 'javascript: void( 0 )', 'javascript:void0', 'javascript:void 0', 'JavaScript:void(0)',
  'javascript:go()', 'mailto:a@b', 'mail to:a@b', 'file:///x', ' fi le:x', '#', '#x', '//', 'http://[bad', 'http://', '?q', 'tel:1', 'https://ü.example/', 'http://a b/', 'http://%zz/', '\u0085/x'];
for (const rawHref of HREFS) {
  const made = extra => ({rawHref, href: rawHref && 'http://example.com/x', attributeNames: ['href'], node: node('a'), ...extra});
  add('crawlable-anchors', {AnchorElements: [
    made(), made({href: ''}), made({role: ' button '}), made({role: ' '}), made({name: 'n'}), made({name: ' '}), made({id: 'i'}),
  ]});
}
const bare = extra => ({rawHref: '', href: '', attributeNames: [], node: node('a'), ...extra});
add('crawlable-anchors', {AnchorElements: [
  bare(), bare({listeners: []}), bare({listeners: [{type: 'click'}]}), bare({attributeNames: ['target']}), bare({attributeNames: ['class']}),
  bare({attributeNames: ['rel', 'class']}), bare({attributeNames: undefined}), bare({attributeNames: ['referrerpolicy'], id: 'x'}),
]});
add('crawlable-anchors', {AnchorElements: undefined});

// hreflang and canonical
const link = (extra = {}) => ({rel: 'alternate', href: 'https://example.com/', hrefRaw: 'https://example.com/', hreflang: 'en', source: 'head', node: node('link'), ...extra});
for (const hreflang of ['en', 'EN-gb', 'zh-Hant-TW', 'x-default', 'X-Default', 'x-other', 'xx', 'zz', 'e', 'eng', 'engl', '', '-en', 'en_US', ' en', 'é', 'cmn', 'aaa', 'aa']) {
  add('hreflang', {LinkElements: [link({hreflang})]});
}
for (const hreflang of ['en.', 'aa.', 'zh.-TW', 'en`', 'aaa`', 'a', 'a``', '..', '.', 'e.n']) add('hreflang', {LinkElements: [link({hreflang})]});
add('hreflang', {LinkElements: [
  link({hrefRaw: '/x'}), link({hrefRaw: 'HTTPS:x'}), link({hrefRaw: '//x/'}), link({hrefRaw: 'http://x', hreflang: 'bad'}), link({hrefRaw: '', hreflang: 'bad'}),
  link({source: 'headers', node: null, hreflang: 'bad'}), link({source: 'headers', hrefRaw: '/h'}), link({source: 'body', hreflang: 'bad'}), link({source: 'other', hreflang: 'bad'}),
  link({node: null, hreflang: 'bad'}), link({rel: 'Alternate', hreflang: 'bad'}), link({rel: 'canonical', hreflang: 'bad'}), link({hrefRaw: '"><b>', hreflang: '"x'}),
]});
const canonical = (hrefRaw, extra = {}) => link({rel: 'canonical', hreflang: '', hrefRaw, href: URL.canParse(hrefRaw, PAGE) ? new URL(hrefRaw, PAGE).href : '', ...extra});
for (const LinkElements of [
  [], [canonical(PAGE)], [canonical('http://example.com/a/page.html')], [canonical('/a/page.html')], [canonical('http://[bad')], [canonical('')],
  [canonical(PAGE), canonical(PAGE)], [canonical('http://example.com/1'), canonical('http://example.com/2')], [canonical('http://example.com/1'), canonical('/2')],
  [canonical('/1'), canonical('http://[bad')], [canonical('/1'), canonical('/2')], [canonical('http://example.com/')], [canonical('http://EXAMPLE.com:80')],
  [canonical('https://example.com/')], [canonical('http://other.com/')], [canonical(PAGE, {source: 'body'})], [canonical(PAGE, {source: 'headers'})],
  [canonical('http://example.com/de'), link({href: PAGE, hreflang: 'en'}), link({href: 'http://example.com/de', hreflang: 'de'})],
  [canonical('http://example.com/de'), link({href: PAGE, hreflang: ''}), link({href: 'http://example.com/de', hreflang: 'de'})],
  [canonical(PAGE), link({href: PAGE, hreflang: 'en'})], [canonical('ftp:x')], [canonical('mailto:x')], [canonical('http://x', {href: null})],
]) add('canonical', {LinkElements});
add('canonical', {LinkElements: [canonical('http://example.com/')], URL: {...URLS, mainDocumentUrl: 'http://example.com/'}, DevtoolsLog: load('http://example.com/')});

// robots-txt
const robots = content => ({RobotsTxt: {status: 200, content}, MetaElements: []});
for (const RobotsTxt of [
  {status: 500, content: null}, {status: 429, content: 'x'}, {status: 428, content: 'x'}, {status: 404, content: null}, {status: 399, content: 'x'}, {status: 200, content: ''},
  {status: null, content: null}, {status: null, content: null, errorMessage: 'net::ERR'}, {status: 200, content: null}, {status: 200, content: 'x', errorMessage: 'e'}, {status: 0, content: 'x'},
]) add('robots-txt', {RobotsTxt});
const ROBOTS = [
  'User-agent: *\nDisallow: /\n', 'User-agent: *\r\nDisallow: /a\rAllow: /a/page\n\n# x', 'Disallow: /', 'user-agent:\nallow: /', 'User-agent: *\nDisallow: x\nAllow: *\nAllow: /$x\nAllow: /x$\nDisallow:',
  'Sitemap: /x\nsitemap: https://x/s.xml\nsitemap: mailto:x\nSitemap: ftp://x\nsitemap:', 'nonsense\nfoo: bar\n : x\n#c\n  \t\n\ufeffUser-agent: *', 'crawl-delay: 1\nclean-param: x\nhost: x\nrequest-rate: 1\nvisit-time: 1\nnoindex: /\ncontent-signal: x\nlicense: x\nagentmap: x\nschemamap: x',
  'User-agent: Googlebot\nDisallow: /\n', 'User-agent: *\nDisallow: /\nUser-agent: Googlebot\nAllow: /\n', 'User-agent: googlebot/2.1\nUser-agent: BINGBOT\nDisallow: /a\n\nUser-agent: *\nDisallow:',
  'User-agent: *\nDisallow: /*?q=\n', 'User-agent: *\nDisallow: /a/page.html$\n', 'User-agent: *\nDisallow: /a/page.html?q=1$\n', 'User-agent: *\nDisallow: /a\nAllow: /b\nAllow: /a\n', 'User-agent: *\nDisallow: /%61\nDisallow: /ü',
  'User-agent: a\nCrawl-delay: 1\nUser-agent: *\nDisallow: /', 'User-agent: *\nSitemap: http://x/\nDisallow: /', 'Disallow: /\nUser-agent: *', 'User-agent: *\nUser-agent:\nDisallow: /',
  'User-agent: archive.org_bot\nUser-agent: DuckDuckBot\nUser-agent: Googlebot\nUser-agent: bingbot\nDisallow: /', 'User-agent: *\n\u00a0Disallow\u00a0:\u00a0/\u00a0',
];
for (const content of ROBOTS) {
  add('robots-txt', robots(content));
  add('is-crawlable', robots(content));
}
const other = 'http://example.com/%c3%bc/A%2fb?x=%3f*$';
add('is-crawlable', {...robots('User-agent: *\nDisallow: /ü/A%2Fb'), URL: {...URLS, mainDocumentUrl: other}, DevtoolsLog: load(other)});
add('is-crawlable', {...robots('User-agent: *\nDisallow: /'), URL: {...URLS, mainDocumentUrl: 'data:text/html,x'}, DevtoolsLog: load('data:text/html,x')});

// is-crawlable: meta elements and headers.
const crawl = (MetaElements, headers = {}) =>
  add('is-crawlable', {RobotsTxt: {status: 404, content: null}, MetaElements: MetaElements.map(m => ({node: node('meta'), ...m})), DevtoolsLog: load(PAGE, 200, headers)});
for (const content of ['', 'noindex', 'NoIndex , follow', 'none', 'noindexx', 'index', 'unavailable_after: 2010-06-25', 'unavailable_after: 25 Jun 2010 15:00:00 PST',
  'unavailable_after:2999-01-01', 'unavailable_after: never', 'unavailable_after', 'unavailable_after: Friday, 25-Jun-10 15:00:00 UTC', undefined]) {
  crawl([{name: 'robots', content}]);
  crawl([], {'X-Robots-Tag': content ?? 'none, x'});
}
crawl([{name: 'googlebot', content: 'noindex'}]);
crawl([{name: 'robots', content: 'noindex'}, {name: 'googlebot', content: 'index'}]);
crawl([{name: 'robots', content: 'noindex'}, {name: 'robots', content: 'index'}]);
for (const value of ['googlebot: noindex', 'Googlebot: noindex', 'Googlebot:noindex\nnoindex', 'bingbot: none\nGooglebot: none', 'otherbot: noindex, noindex', ' noindex', 'max-snippet:-1, noindex',
  'Googlebot: unavailable_after: 2010-06-25', 'UNAVAILABLE_AFTER: 2010-06-25', ': noindex', 'a,b: noindex']) {
  crawl([], {'x-robots-tag': value, 'Other': 'noindex'});
}
crawl([{name: 'robots', content: 'none'}], {'X-Robots-Tag': 'noindex'});

add('structured-data', {});
add('entities', {});
for (const DevtoolsLog of LOGS) add('entities', {DevtoolsLog});
const EXTENSION = 'chrome-extension://abcdefgh';
add('entities', {
  DevtoolsLog: [
    {method: 'Runtime.executionContextCreated', params: {context: {origin: EXTENSION, name: 'My extension'}}},
    ...load(), ...['https://www.google-analytics.com/analytics.js', 'https://www.youtube.com/embed', 'https://ssl.google-analytics.com/ga.js', 'https://cdn.example.com/x',
      'https://example.com/y', `${EXTENSION}/x.js`, 'chrome-extension://other/x.js', 'data:text/css,x', 'blob:http://example.com/1', 'https://a.example.co.uk/', 'http://127.0.0.1:81/',
      'http://[::1]/', 'ws://socket.example.com/', 'https://www.googletagmanager.com/gtm.js', 'chrome://version/'].flatMap((url, i) => load(url).map(e => ({...e, params: {...e.params, requestId: `r${i}`}}))),
  ],
});
add('entities', {URL: {finalDisplayedUrl: 'https://www.youtube.com/'}, DevtoolsLog: load('https://i.ytimg.com/x')});

const localized = value => {
  const box = {value};
  const paths = format.replaceIcuMessages(box, 'en-US');
  return {result: JSON.parse(JSON.stringify(box.value ?? null)), paths};
};
const AUDITS = {'structured-data': 'manual/structured-data'};
const answer = async (id, artifacts) => {
  if (id === 'entities') return localized(await Runner.getEntityClassification(artifacts, {computedCache: new Map()}));
  const {default: implementation} = await official(`core/audits/seo/${AUDITS[id] ?? id}.js`);
  const warnings = [];
  const result = await Runner._runAudit({implementation, options: {}}, artifacts, {settings: {}, computedCache: new Map()}, warnings);
  delete result.errorStack;
  return localized(result);
};

const DATES = [
  '', ' ', '2010', '2010-06', '2010-06-25', ' 2010-06-25', '2010-6-5', '2010/06/25', '06/25/2010', '6-25-10', '25/06/2010', '2010-06-25t15:00', '2010-06-25t15:00z', '2010-06-25t15:00:00.123z',
  '2010-06-25t15:00:00+08:00', '2010-06-25t15:00:00+0800', '2010-06-25t24:00:00z', '2010-06-25t24:00:01z', '2010-06-25t25:00z', '2010-13-01', '2010-02-31', '2010-06-25 15:00:00', '2010-06-25 15:00:00 +0200',
  '25 jun 2010 15:00:00 pst', 'fri, 25 jun 2010 15:00:00 gmt', 'jun 25 2010', 'june 25 2010', '25-jun-2010', '25-jun-10 15:00:00 utc', '25 jun', 'jun', '25 junk 2010', '25 foo 2010', 'jun 25 2010 3 pm', 'jun 25 2010 3:00 pm',
  'jun 25 2010 13:00 pm', 'jun 25 2010 12:00 am', 'jun 25 2010 3:00pm', 'jun 25 2010 10:20:30.456', 'jun 25 2010 10:20:30.4567', 'jun 25 2010 10::20', 'jun 25 2010 gmt+8', 'jun 25 2010 10:00 gmt+0800', 'jun 25 2010 10:00 gmt-08:30',
  'jun 25 2010 (comment) 10:00', 'jun 25 2010 (nested (c)) 10:00', 'jun 25 2010 )', '(only)', '+012010-06-25', '-002010-06-25', '-000000-01-01', '+12010-06-25', '99 jan 1', '1 jan 49', '1 jan 50', '1 jan 99', '1 jan 100', '1 2 3', '1 2 3 4',
  '32 jan 2010', '2010 jan 5', '123456789012345678901234567890', '1/2/99999999', '271821-04-20', '+275760-09-13t00:00:00.001z', '+275760-09-13', '2010-06-25z', '2010-06-25 z', '2010.06.25', '25.06.2010', 'x-08:10:20:30.5jan 1 99', '10:00-5010:00 1 1', '10:00-5010199:00 1 1', '1/1/99999999999', '999999999', '2010-06-25t15:00:00 z',
  '2010-06-25t15:00:00z x', 'x 2010-06-25', 'x2010', 'now', '12:00', '2010-06-25t', '2010 est', '2010 est 5', 'jun 25 2010 10:00 est', 'jun 25 2010 10:00 -5', 'jun 25 2010 10:00 -05:30', 'jun 25 2010 10:00 -123456', 'jun 25, 2010', 'jun\t25\n2010',
  '２０１０', '2010-06-25é', 'é 2010', '25 июн 2010',
];

if (random) {
  // The same seed gives the same cases.
  let seed = Number(process.env.SEED ?? 1);
  const below = n => {
    seed = (Math.imul(seed, 1103515245) + 12345) & 0x7fffffff;
    return (seed >>> 8) % n;
  };
  const pick = list => list[below(list.length)];
  const made = (pieces, most) => Array.from({length: 1 + below(most)}, () => pick(pieces)).join('');
  const words = ['jan', 'june', 'dec', 'am', 'pm', 'z', 'gmt', 'utc', 'est', 'pdt', 't', 'fri', 'x', 'é', ' ', ' ', ' ', '-', '+', ':', '::', '.', ',', '/', '(', ')', '(a)', '\t',
    '0', '1', '5', '06', '12', '13', '24', '25', '31', '32', '59', '60', '99', '100', '0800', '2010', '1999', '010', '002010', '123456789', '2010-06-25', '2010-06', '15:00', '15:00:00', '10:20:30.5', 't15:00', '-08:00'];
  DATES.length = 0;
  for (let i = 0; i < 60000; i++) DATES.push(made(words, 8));
  const lines = ['User-agent: *', 'User-agent: Googlebot', 'user-agent: bingbot/1', 'User-agent:', 'Disallow: ', 'Allow: ', 'disallow:', 'Sitemap: http://x/', 'Crawl-delay: 1', '#', 'x', ': ', ''];
  const parts = ['/', '/a', '/page', '*', '$', '?q', '=1', '.html', '%61', '%2f', 'ü', 'b', ' ', '#c', '%', 'P'];
  const paths = ['/a/page.html?q=1', '/', '/a', '/a/%61%2Fb?q=1$', '/%C3%BC*b/page$', '/page?q=1&*', '/a//a/a/a'];
  cases.length = 0;
  for (let i = 0; i < 6000; i++) {
    const content = Array.from({length: 1 + below(8)}, () => pick(lines) + (below(4) ? made(parts, 5) : '')).join(pick(['\n', '\r\n', '\r']));
    const url = `http://example.com${pick(paths)}`;
    add('robots-txt', robots(content));
    add('is-crawlable', {...robots(content), URL: {...URLS, mainDocumentUrl: url}, DevtoolsLog: load(url)});
  }
  const many = (most, make) => Array.from({length: below(most + 1)}, make);
  const some = (from, make) => from.filter(() => below(2)).map(make);
  const urls = ['', PAGE, `${PAGE}#x`, 'http://example.com/', 'https://example.com/', 'https://example.com', 'HTTP://Example.com/A b', '/', '//x.y/z', 'a/b', '#', '?q', 'http://', 'http://[::1', 'https:', 'mailto:a@b', ' MailTo: a', 'javascript:void(0)', 'javascript: void( 0 )', 'JavaScript:x', 'file:///a', 'file: x', 'tel:1', 'data:,x', 'about:blank', 'chrome://version', 'chrome://chrome/version/', 'http://a.b\u00fc/\u4e2d?\u4e2d', 'https://www.youtube.com/x', 'https://cdn.example.co.uk/x', 'chrome-extension://abc/x.js', 'blob:http://a.b/c', 'http://localhost:3/', 'http://1.2.3.4/', 'https://a.github.io/', 'ws://x.y/', '\u00a0', '\ufeff', '\u0085'];
  const directives = ['noindex', 'NoIndex ', 'none', 'index', 'all', 'nofollow', '', 'unavailable_after: 25 Jun 2010 15:00:00 PST', 'unavailable_after:2999-01-01', 'unavailable_after', 'Unavailable_After: 2010-01-01', 'googlebot: noindex', 'Googlebot: none', 'Googlebot:noindex', 'bingbot: nofollow', ': noindex', 'x: noindex', 'noindex: x'];
  const listed = () => many(3, () => pick(directives)).join(pick([',', ', ', ' ']));
  const links = ['click here', 'Click Here ', 'more', '\u9019\u88e1', 'aqu\u00ed', 'x', '', ' ', 'http://a.b/c', 'HTTPS://a.b', 'http://a b', 'https://', 'ici', '\u3053\u3061\u3089', 'mais informa\u00e7\u00f5es'];
  for (let i = 0; i < 4000; i++) {
    const link = () => ({
      rel: pick(['canonical', 'alternate', 'alternate', 'x']), href: pick(urls), hrefRaw: pick(urls),
      hreflang: pick(['', 'en', 'EN-us', 'x-default', 'X-Default', 'xx', 'zh-Hant-TW', 'aaa', 'zzz', 'e', 'nope', '-', 'en ', '\u00e9n', 'es-419', 'qaa', 'cmn', 'en.', 'en`', 'z.', '`', 'ja.-JP']),
      source: pick(['head', 'headers', 'body']), node: pick([null, node('link')]),
    });
    add('canonical', {LinkElements: many(4, link)});
    add('hreflang', {LinkElements: many(4, link)});
    const anchor = () => ({
      rel: pick(['', '', 'nofollow', 'x nofollowx', 'NOFOLLOW']), href: pick(urls), rawHref: pick(urls), text: pick(links), role: pick(['', '', '', ' ', 'button']),
      name: pick(['', '', '', ' ', 'x']), id: pick(['', '', 'x']), listeners: pick([undefined, [], [{type: 'click'}]]), textLang: pick([undefined, '', 'en', 'en-US', 'es', 'ja', 'zh', 'xx', 'EN']),
      attributeNames: some(['href', 'target', 'download', 'ping', 'rel', 'hreflang', 'type', 'referrerpolicy', 'class'], x => x), node: node('a'),
    });
    const at = {...URLS, finalDisplayedUrl: pick([PAGE, PAGE, 'about:blank', 'chrome://version/', 'http://example.com/'])};
    add('crawlable-anchors', {AnchorElements: many(3, anchor), URL: at});
    add('link-text', {AnchorElements: many(3, anchor), URL: at});
    const meta = () => ({name: pick(['robots', 'googlebot', 'bingbot', 'description', 'Robots', 'duckduckbot', 'archive.org_bot']), content: pick([undefined, listed(), listed(), ' x ']), property: '', node: node('meta')});
    const headers = Object.fromEntries(some(['X-Robots-Tag', 'x-robots-tag', 'x'], name => [name, [listed(), listed()].slice(below(2)).join('\n')]));
    const metas = many(4, meta);
    add('meta-description', {MetaElements: metas});
    add('is-crawlable', {MetaElements: metas, RobotsTxt: {status: 404, content: null}, DevtoolsLog: load(PAGE, 200, headers)});
    // Requests in any order, also with events that do not fit.
    const id = () => String(below(3));
    const event = () => pick([
      () => sent(id(), pick(urls), {type: pick(['Document', 'Document', 'Script', undefined]), frameId: pick(['F', 'G'])}),
      () => sent(id(), pick(urls), {redirectResponse: response(pick(urls), 302)}),
      () => received(id(), pick([PAGE, PAGE, ...urls]), pick([200, 404, 503]), {}),
      () => finished(id()), () => failed(id()),
      () => ({method: 'Page.frameDetached', params: {frameId: pick(['F', 'G']), reason: pick(['remove', 'swap'])}}),
      () => ({method: 'Target.detachedFromTarget', params: {sessionId: 'S'}}),
      () => ({method: 'Runtime.executionContextCreated', params: {context: {origin: pick(urls), name: pick(['', 'Ext'])}}}),
    ])();
    const log = [...(below(2) ? load() : []), ...many(9, () => ({...event(), ...(below(4) ? {} : {sessionId: 'S'})}))];
    add('http-status-code', {DevtoolsLog: log});
    add('entities', {DevtoolsLog: log, URL: {...URLS, mainDocumentUrl: pick(urls)}});
  }
}
const audits = [];
for (const {audit, artifacts} of cases) {
  const file = `core/audits/seo/${AUDITS[audit] ?? audit}.js`;
  const needed = audit === 'entities' ? ['URL', 'DevtoolsLog'] : (await official(file)).default.meta.requiredArtifacts;
  const given = Object.fromEntries(Object.entries(artifacts).filter(([name]) => needed.includes(name)));
  audits.push({audit, artifacts: given, ...await answer(audit, given)});
}
write('audits.json', audits);
write('dates.json', DATES.map(text => ({text, time: Date.parse(text)})));

// Whole reports. The settings of the artifacts must be those of the run, so a copy says that
// these audits were asked for.
const ONLY = ['canonical', 'crawlable-anchors', 'hreflang', 'http-status-code', 'is-crawlable', 'link-text', 'meta-description', 'robots-txt', 'structured-data'];
// The run `changed` is `full` with these changes: frameworks, artifacts that are errors or
// missing, no screenshot, and a page with a name of its own. `tests/lighthouse_audit.rs` has a
// copy of them.
const CHANGES = {
  Stacks: ['react', 'x', 'wordpress', 'react'].map(id => ({detector: 'js', id, name: id})),
  MetaElements: {
    sentinel: '__LighthouseErrorSentinel', code: 'NO_FCP', stack: 'LighthouseError: NO_FCP\n    at x', properties: {},
    cause: {sentinel: '__ErrorSentinel', message: 'inner', stack: 'Error: inner\n    at y'},
  },
  AnchorElements: {sentinel: '__ErrorSentinel', message: 'Protocol error (Runtime.evaluate): "gone"', stack: 'Error: gone\n    at z'},
  RobotsTxt: undefined,
  Accessibility: {sentinel: '__ErrorSentinel', message: 'axe', stack: 'Error: axe'},
};
if (!random) {
  const runs = path.join(fixtures, 'official/runs');
  const seo = path.join(fixtures, 'official/seo');
  fs.mkdirSync(seo, {recursive: true});
  for (const name of [...fs.readdirSync(runs), 'changed']) {
    const source = path.join(runs, name === 'changed' ? 'full' : name);
    for (const locale of ['en-US', 'zh-TW']) {
      const work = fs.mkdtempSync(path.join(os.tmpdir(), 'rush-lighthouse-'));
      try {
        fs.mkdirSync(path.join(work, 'artifacts'));
        for (const file of fs.readdirSync(path.join(source, 'artifacts'))) {
          let bytes = zlib.gunzipSync(fs.readFileSync(path.join(source, 'artifacts', file)));
          if (file === 'artifacts.json.gz') {
            const artifacts = JSON.parse(bytes);
            artifacts.settings.onlyAudits = ONLY;
            if (name === 'changed') {
              Object.assign(artifacts, CHANGES);
              artifacts.settings.disableFullPageScreenshot = true;
            }
            bytes = JSON.stringify(artifacts);
          }
          fs.writeFileSync(path.join(work, 'artifacts', file.replace(/\.gz$/, '')), bytes);
        }
        const {url, flags, status} = JSON.parse(fs.readFileSync(path.join(source, 'run.json')));
        if (name === 'changed') flags.push('--disable-full-page-screenshot');
        const run = spawnSync(process.execPath, [path.join(lighthouse, 'cli/index.js'), url, ...flags,
          '-A=artifacts', `--only-audits=${ONLY}`, '--output=json', '--output=csv', '--output-path=out', `--locale=${locale}`],
        {cwd: work, env: {PATH: process.env.PATH, HOME: work, TZ: 'UTC'}, encoding: 'utf8'});
        if (run.status !== (name === 'changed' ? 1 : status)) throw new Error(`${name}: ${run.stderr}`);
        for (const kind of ['json', 'csv']) {
          let bytes = fs.readFileSync(path.join(work, `out.report.${kind}`));
          if (kind === 'json') {
            // The calls of an error of this run name local files; rush has none (027 section 7.4).
            const report = JSON.parse(bytes);
            for (const audit of Object.values(report.audits)) {
              if (audit.errorStack?.includes('file://')) audit.errorStack = audit.errorStack.split('\n')[0];
            }
            bytes = JSON.stringify(report, null, 2);
          }
          fs.writeFileSync(path.join(seo, `${name}.${locale}.${kind}.gz`), zlib.gzipSync(bytes, {level: 9}));
        }
      } finally {
        fs.rmSync(work, {recursive: true});
      }
    }
  }
}
