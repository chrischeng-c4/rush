// Records how http-link-header 1.1.4 reads `Link` headers (027 section 7.5).
//
//   LIGHTHOUSE_DIR=<prefix>/node_modules/lighthouse node scripts/lighthouse-link-cases.mjs
//
// Writes tests/fixtures/lighthouse/unit-cases/links.json: the header, and either the error or
// what Lighthouse uses of each link. With `--random=<dir>`, many random headers to <dir>.
import fs from 'node:fs';
import {createRequire} from 'node:module';
import path from 'node:path';

const require = createRequire(path.join(path.resolve(process.env.LIGHTHOUSE_DIR ?? ''), 'package.json'));
const {version} = require('http-link-header/package.json');
if (version !== '1.1.4') throw new Error(`http-link-header must be 1.1.4, but it is ${version}`);
const LinkHeader = require('http-link-header');

const HEADERS = [
  '', ' ', '</a>', '</a>;', '</a>,', '</a>,,</b>', ' </a> ; rel=canonical ', '</a>; rel=canonical, </b>; rel="next"',
  '</a>; rel="preload stylesheet"; as=style', '</a>; rel="a  b"', '</a>; REL=Alternate; HrefLang=EN-us', '</a>; rel=a; rel=b',
  '</a>; rel=""; rel=b', '</a>; rel=', '</a>; rel', '</a>; nopush', '</a>; nopush; rel=preload', '</a>; rel=preload; nopush',
  '</a>; nopush, </b>; rel=x', '</a>; hreflang=en; hreflang=de; hreflang=fr', '</a>; hreflang=""; hreflang=de',
  '</a>; as=x; as=y; rel=z', '</a>; uri=other', '</a>; type=TEXT/Html; rel=a', '</a>; crossorigin; rel=preload',
  '</a>; crossorigin=anonymous; fetchpriority=high', '</a>; crossorigin="use-credentials"', '</a> rel=x', '<a', 'a', '</a> </b>',
  '</a>; title="a;b,c"; rel=x', '</a>; title="a\\"b"; rel=x', '</a>; title="open', '</a>; hreflang="open\\', '</a>; hreflang="a"b; rel=x',
  '</a>; hreflang = en ; rel = "x"', '</a>; hreflang= ; rel=x', '</a>; hreflang=;rel=x', '</a>; hreflang=,</b>', '</a>; hreflang=a b c; rel=x',
  "</a>; title*=UTF-8'en'%e2%82%ac; rel=x", "</a>; title*=UTF-8''%zz", '</a>; title*=x', "</a>; title*=''", '</a>; title*=', '</a>; title*=""',
  "</a>; title*='en'x", "</a>; title*=iso-8859-1'EN'%e4; rel=x", "</a>; hreflang*=UTF-8'en'de", "</a>; rel*=UTF-8'en'x", '</a>; =x; rel=y',
  '</a>; ;; rel=y', '<>; rel=x', '< /a >; rel=x', '</a>;\trel=x', '\u00a0</a>\u00a0;\ufeffrel=x', '</a>; hreflang=ü\u{1f600}; rel=É', 'ü', '</a>\u{1f600}',
  '</a>\r\n ; rel=x', '</a>; rel=x\n\t, </b>', '</a>; hreflang="a\r\n b"', '</a>; rel="x', '</a>; rel="x"y', '</a>;rel=x;', '</a>;rel=x,', '</a>;"',
  '</a>;"x"', '</a>;,', '</a>; rel=x, y', '</a>; rel=x, <b', "</a>; title*=UTF-8'en'\n", "</a>; title*=UTF-8'en'a'b'c", "</a>; title*='x",
];
const random = process.argv.find(a => a.startsWith('--random='))?.slice('--random='.length);
if (random) {
  let seed = Number(process.env.SEED ?? 1);
  const below = n => {
    seed = (Math.imul(seed, 1103515245) + 12345) & 0x7fffffff;
    return (seed >>> 8) % n;
  };
  const pieces = [
    '<', '>', '</a>', '</a>', '<http://x/?a=b;c,d>', ';', ';', ';', ',', ', ', '=', '=', '"', '"', '\\', ' ', '\t', '\r\n ', '\n', "'", '*', '%41',
    '%', 'rel', 'rel=x', 'rel="a b"', 'hreflang', 'hreflang=en', 'as', 'uri', 'title*', "UTF-8'en'x", "'", 'crossorigin', 'fetchpriority=low', 'type',
    'A', 'é', '\u{1f600}', '\u00a0', '\ufeff', 'İ', '',
  ];
  HEADERS.length = 0;
  for (let i = 0; i < 100000; i++) {
    const start = below(3) ? '</a>;' : '';
    HEADERS.push(start + Array.from({length: below(12)}, () => pieces[below(pieces.length)]).join(''));
  }
}
const USED = ['rel', 'uri', 'hreflang', 'as', 'crossorigin', 'fetchpriority'];
const cases = HEADERS.map(header => {
  try {
    const refs = LinkHeader.parse(header).refs;
    return {header, links: refs.map(ref => USED.map(name => ref[name] ?? null))};
  } catch (error) {
    return {header, error: error.message.toWellFormed()};
  }
});
const out = random ?? path.join(import.meta.dirname, '../tests/fixtures/lighthouse/unit-cases');
fs.mkdirSync(out, {recursive: true});
fs.writeFileSync(path.join(out, 'links.json'), `[\n${cases.map(c => JSON.stringify(c)).join(',\n')}\n]\n`);
