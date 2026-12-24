// Records how the official Lighthouse formats messages, finds root domains and third parties,
// and how Node parses URLs (027 sections 7.2 and 7.3).
//
//   LIGHTHOUSE_DIR=<prefix>/node_modules/lighthouse node scripts/lighthouse-unit-cases.mjs
//
// Writes tests/fixtures/lighthouse/unit-cases/{messages,urls,domains}.json. With
// `--random=<dir>`, it writes many random URLs and every known domain to <dir> instead;
// LIGHTHOUSE_UNIT_CASES=<dir> makes the tests of src/lighthouse read them.
import fs from 'node:fs';
import path from 'node:path';
import {pathToFileURL} from 'node:url';

const root = path.resolve(import.meta.dirname, '..');
const lighthouse = path.resolve(process.env.LIGHTHOUSE_DIR ?? '');
const {version} = JSON.parse(fs.readFileSync(path.join(lighthouse, 'package.json'), 'utf8'));
if (version !== '13.9.1') throw new Error(`Lighthouse must be 13.9.1, but it is ${version}`);
const official = file => import(pathToFileURL(path.join(lighthouse, file)).href);
const format = await official('shared/localization/format.js');
const {default: UrlUtils} = await official('core/lib/url-utils.js');
const {default: thirdPartyWeb} = await official('core/lib/third-party-web.js');

const random = process.argv.find(a => a.startsWith('--random='))?.slice('--random='.length);
const out = random ?? path.join(root, 'tests/fixtures/lighthouse/unit-cases');
fs.mkdirSync(out, {recursive: true});
const write = (name, cases) =>
  fs.writeFileSync(path.join(out, name), `[\n${cases.map(c => JSON.stringify(c)).join(',\n')}\n]\n`);

// Every message with a placeholder or an escape, in both languages, with several values.
const NUMBERS = [0, 1, 2, 5, 14, 15, 1000, 1234.5, 2048, 1234567.89, 1.005, -3];
const messages = [];
for (const locale of ['en-US', 'zh-TW']) {
  const file = path.join(lighthouse, `shared/localization/locales/${locale}.json`);
  for (const [id, {message}] of Object.entries(JSON.parse(fs.readFileSync(file, 'utf8')))) {
    if (!/[{\\]/.test(message)) continue;
    const names = new Set([...message.matchAll(/(?<!\\)\{\s*(\w+)\s*[,}]/g)].map(m => m[1]));
    const counted = new Set([...message.matchAll(/\{\s*(\w+)\s*,/g)].map(m => m[1]));
    for (const number of counted.size ? NUMBERS : [404]) {
      const values = Object.fromEntries([...names].map(name =>
        [name, counted.has(name) || !counted.size && name.endsWith('Code') ? number : `<${name}'s #1>`]));
      const icu = {i18nId: id, values, formattedDefault: ''};
      messages.push({locale, id, values, text: format.getFormatted(icu, locale)});
    }
  }
}
write('messages.json', messages);

const BASE = 'http://example.com:8080/a/b/c?q=1#frag';
const URLS = [
  'http://example.com', 'HTTP://EXAMPLE.com:80/', 'https://example.com:443/x', 'http://example.com:443',
  'http://example.com:0', 'http://example.com:65535', 'http://example.com:65536', 'http://example.com:8a',
  'http://example.com:', 'http://example.com:/x', 'http://u:p@host/', 'http://u@host', 'http://@host',
  'http://:p@host', 'http://a b@host/', 'http://u:p:q@host/x@y', 'http://', 'http:///x', 'http:example.org',
  'http:/example.org', 'http:\\\\example.org\\a\\b', 'https:foo', '//other.test/x', '///other.test', '/abs',
  'rel', './rel', '../rel', '../../../rel', '.', '..', '', '?', '#', '?x=1', '#y', '/a/./b/../c', '/a/%2e/b',
  '/a/%2E%2e/b', '/a/..', '/a/.', '/a//b', '\\x\\y', ' /trim ', '\t/ta\tb\n', 'http://ex\tample.com/',
  'http://exa mple.com/', 'http://exa%20mple.com', 'http://ex%61mple.com', 'http://a%00b', 'http://a<b',
  'http://a>b', 'http://a^b', 'http://a|b', 'http://a%b', 'http://a%zz', 'http://[::1]', 'http://[::1]:81/x',
  'http://[1:2:0:0:3:0:0:0]', 'http://[1:0:0:2:0:0:0:3]', 'http://[2001:DB8::1]', 'http://[::ffff:1.2.3.4]',
  'http://[::1.2.3]', 'http://[1:2:3:4:5:6:7]', 'http://[1:2:3:4:5:6:7:8:9]', 'http://[::1', 'http://[::g]',
  'http://[]', 'http://[::1]x', 'http://1.2.3.4', 'http://1.2.3', 'http://1', 'http://0x7f.1', 'http://017.1',
  'http://256.1.1.1', 'http://1.2.3.256', 'http://1.2.3.4.5', 'http://4294967296', 'http://4294967295',
  'http://1.2.3.4.', 'http://1.2.3.08', 'http://a.1', 'http://a.1x', 'http://0x', 'http://a.0x', 'http://.',
  'http://..', 'http://a..b', 'http://.a', 'http://a.', 'http://-a-.test', 'http://a_b.test', 'http://a*b',
  'http://bücher.example/ä?ö#ü', 'http://BÜCHER.example', 'http://xn--bcher-kva.example', 'http://xn--a',
  'http://faß.de', 'http://日本語。テスト/', 'http://ａｂｃ.test', 'http://a\u00adb.test', 'http://%C3%BC.test',
  'http://%ff.test', 'http://\u200d.test', 'http://xn--zn7c.com', 'http://xn--', 'http://א1.test/', 'http://1א.test/',
  '/path with space', '/"quoted"<x>`y`{z}', "/it's", "?it's", '?"<>#"<>`', '?a b', '/%', '/%zz', '/^|', '?^|`{}',
  '/a;b=c,d:e@f&g=h+i$j!k*l(m)', '/\u0001\u007f', '/\u{1f600}', '?\u{1f600}', '#\u{1f600}', '#a b"c<d>e`f',
  'javascript:void(0)', 'javascript:alert( 1 )', 'JavaScript:x y#z w', 'mailto:someone', 'tel:+1 23', 'data:text/html,<b> x</b> ',
  'data:,a b ', 'data:,a b #c', 'about:blank', 'about:blank#x', 'blob:http://example.com/uuid', 'blob:x', 'blob:https://a.test:444/1',
  'foo://bar/baz', 'foo://Bar/../baz', 'foo://', 'foo:///x', 'foo://h:99999', 'foo://h:80/', 'foo:/a/../b', 'foo:/..//p',
  'foo:a/../b', 'foo://a b', 'foo://a%b', 'foo://a<b', 'foo://ü/ü', 'foo://[::1]', 'foo://u:p@h', 'foo://u@', 'foo:', 'foo',
  '1foo:bar', 'f+o-o.1:bar', 'fo_o:bar', ':', ':a', 'http', 'http:', 'https:', 'http:?x', 'http:#x', 'https:/', 'https:?x',
  'ws://a.test:80', 'wss://a.test:443/x', 'ftp://a.test:21/x', 'ftp://a.test:22/x', 'file:x', 'FILE:/x', 'file://host/x',
  'file://localhost/x', 'file:c:/x', 'file:/C|/x/..', 'file:/C:/..', 'file://C:/x', 'file:?q', 'file:#h', 'file://h:80/', 'file://%43%3A',
  'chrome://settings/', 'chrome://version', 'chrome-extension://abcdefgh/page.html', 'chrome-error://chromewebdata/',
  'view-source:http://a.test/', 'intent://x#Intent;end', 'http://a.test/?q=ü&r=%', 'http://a.test/%7Ea', 'http://a.test/%e4',
  'http://a.test/a?b?c#d#e', 'http://a.test?x', 'http://a.test#x', 'http://a.test\\x', 'http://a.test/x\\y?z\\w',
  `http://${'a'.repeat(64)}.test/`, `http://${'a.'.repeat(130)}test/`, 'http://ab--c.test', 'http://xn--ab--c.test',
];
const parts = ['href', 'origin', 'protocol', 'username', 'password', 'host', 'hostname', 'port', 'pathname', 'search', 'hash'];
const parse = (input, base) => {
  const url = URL.parse(input, base);
  return url && Object.fromEntries(parts.map(part => [part, url[part]]));
};
const urls = [];
for (const input of URLS) {
  urls.push({input, url: parse(input)});
  urls.push({input, base: BASE, url: parse(input, BASE)});
}
for (const [input, base] of [
  ['x', 'about:blank'], ['#x', 'about:blank'], ['', 'about:blank'], ['x', 'data:,y'], ['x', 'foo://h/a/b'],
  ['/x', 'foo://h/a/b'], ['//i/x', 'foo://h/a/b'], ['..', 'foo:/a/b'], ['x', 'file://h/C:/a'], ['/x', 'file://h/C:/a'],
  ['../../x', 'file://h/C:/a/b'], ['//i/x', 'file://h/a'], ['C|/x', 'file://h/a'], ['?x', 'http://a.test/b?c#d'],
  ['http:x', 'http://a.test/b/c'], ['http:x', 'https://a.test/b/c'], ['x', 'not a url'], ['//x', 'https://a.test'],
]) urls.push({input, base, url: parse(input, base)});

if (random) {
  // The same seed gives the same cases.
  let seed = Number(process.env.SEED ?? 1);
  const below = n => {
    seed = (Math.imul(seed, 1103515245) + 12345) & 0x7fffffff;
    return (seed >>> 8) % n;
  };
  const pick = list => list[below(list.length)];
  const pieces = [
    'http:', 'https:', 'file:', 'foo:', 'ws:', 'ftp:', 'blob:', 'data:', 'javascript:', '/', '//', '///', '\\',
    '.', '..', '%2e', '%2E%2e', '?', '#', '@', ':', ':80', ':443', '8080', 'a', 'b.c', 'example.com', 'EX.com',
    'C:', 'C|', 'c:', '|', '[::1]', '[', ']', '[1:2::3]', '[::ffff:1.2.3.4]', '1.2.3.4', '0x10', '010', '1',
    '256', '%', '%41', '%zz', '%c3%bc', 'ü', '日本', '。', 'ß', 'xn--bcher-kva', 'xn--', ' ', '\t', '\n', '<',
    '>', '"', '`', '{', '}', '^', "'", '&', '=', '-', '_', '~', '\u{1f600}', '\0', '\x7f', '\u00ad', '\u200d',
    'é', 'e\u0301', 'א', 'localhost',
  ];
  const bases = [
    'http://example.com/a/b?c#d', 'https://u:p@h:81/x/', 'file://h/C:/a/b', 'file://h/a/b?q', 'foo://h/a/b',
    'foo:/a/b', 'foo:opaque', 'about:blank', 'ws://a/', 'blob:x',
  ];
  urls.length = 0;
  for (let i = 0; i < 40000; i++) {
    const input = Array.from({length: 1 + below(8)}, () => pick(pieces)).join('');
    const base = below(2) ? pick(bases) : undefined;
    urls.push({input, base, url: parse(input, base)});
  }
}
write('urls.json', urls);

const DOMAINS = [
  'http://127.0.0.1:8317/full.html', 'http://[::1]:80/', 'http://localhost/', 'http://insecure.test:8317/',
  'https://www.example.com/', 'https://a.b.example.co.uk/x', 'https://co.uk/', 'https://uk/', 'https://example.co.uk./',
  'https://www.ck/', 'https://x.www.ck/', 'https://a.ck/', 'https://b.a.ck/', 'https://c.b.a.ck/', 'https://kawasaki.jp/',
  'https://city.kawasaki.jp/', 'https://x.city.kawasaki.jp/', 'https://a.kawasaki.jp/', 'https://b.a.kawasaki.jp/',
  'https://me.github.io/', 'https://a.b.unknowntld/', 'https://bücher.example.公司.cn/', 'https://食狮.公司.cn/',
  'https://a_b.example.com/', 'https://-a.example.com/', 'https://a-.example.com/', 'https://a..example.com/',
  'https://.example.com/', `https://${'a'.repeat(64)}.example.com/`, 'https://com/', 'https://x.com/', 'https://x.net.au/',
  'https://www.google-analytics.com/analytics.js', 'https://ssl.google-analytics.com/ga.js', 'https://stats.g.doubleclick.net/r',
  'https://googleads.g.doubleclick.net/', 'https://fonts.googleapis.com/css', 'https://ajax.googleapis.com/x', 'https://maps.googleapis.com/',
  'https://storage.googleapis.com/', 'https://www.googletagmanager.com/gtm.js', 'https://www.youtube.com/embed/x', 'https://youtube.com/',
  'https://connect.facebook.net/en_US/sdk.js', 'https://www.facebook.com/tr', 'https://platform.twitter.com/widgets.js',
  'https://cdn.jsdelivr.net/npm/x', 'https://cdnjs.cloudflare.com/x', 'https://unpkg.com/x', 'https://js.stripe.com/v3',
  'https://cdn.shopify.com/s', 'https://static.hotjar.com/c', 'https://example.org/?u=https://www.facebook.com/tr',
  'https://WWW.FACEBOOK.com/', 'https://a.b.c.fbcdn.net/x', 'https://www.gstatic.com/x', 'https://s.w.org/x', 'https://x.wp.com/',
  'https://sub.co.jp/', 'https://a.sub.co.jp/', 'https://www.googleadservices.com/x', 'chrome-extension://abcdefgh/page.html',
  'data:text/html,https://www.facebook.com/', 'blob:https://www.facebook.com/1', 'about:blank', 'https://amazonaws.com/',
  'https://bucket.s3.amazonaws.com/x', 'https://d1.cloudfront.net/x', 'https://1.2.3.4/', 'https://u:p@h/',
  'http://1.2.3../', 'http://1.2.3.4../', 'http://256.1.1.1../', 'http://a.b.1../', 'http://x.0x../', 'http://x.0x1f../',
  'http://a.1b../', 'http://a.0xg../', 'http://a.example.com../',
];

if (random) {
  DOMAINS.length = 0;
  const entities = fs.readFileSync(path.join(lighthouse, '../third-party-web/dist/entities-nostats.json'), 'utf8');
  const list = path.join(root, 'third_party/ported/public-suffix-list-12c041c/public_suffix_list.dat');
  const known = [
    ...JSON.parse(entities).flatMap(entity => entity.domains),
    ...fs.readFileSync(list, 'utf8').split('\n').filter(line => line && !line.startsWith('//')),
  ];
  for (const name of known) {
    const host = name.replace(/^(\*\.|!)/, '');
    for (const prefix of ['', 'x.', 'y.x.']) DOMAINS.push(`https://${prefix}${host}/p?q`);
  }
  // Lighthouse asks for the root domain of http and https URLs only.
  DOMAINS.push(...urls.map(c => c.url?.href ?? '').filter(url => /^https?:/.test(url)));
}
write('domains.json', DOMAINS.filter(url => URL.canParse(url)).map(url => {
  const entity = thirdPartyWeb.getEntity(url);
  return {
    url,
    rootDomain: UrlUtils.getRootDomain(url),
    entity: entity ? {name: entity.name, homepage: entity.homepage, category: entity.category} : null,
  };
}));
