#!/usr/bin/env node
// Prints the data of src/lighthouse/data/report.z and langs.z as JSON, from official
// Lighthouse 13.9.1. scripts/lighthouse-data.py runs it.
//
//   LIGHTHOUSE_DIR=<prefix>/node_modules/lighthouse node scripts/lighthouse-report-data.mjs

import fs from 'node:fs';
import path from 'node:path';
import {pathToFileURL} from 'node:url';

const lighthouse = process.env.LIGHTHOUSE_DIR ?? '';
const load = file => import(pathToFileURL(path.join(lighthouse, file)).href);

const SEO = [
  'canonical', 'crawlable-anchors', 'hreflang', 'http-status-code', 'is-crawlable', 'link-text',
  'meta-description', 'robots-txt', 'manual/structured-data',
];

const audits = {};
for (const name of SEO) {
  const {meta} = (await load(`core/audits/seo/${name}.js`)).default;
  const {id, title, failureTitle, description, requiredArtifacts, scoreDisplayMode} = meta;
  audits[id] = {title, failureTitle, description, requiredArtifacts, scoreDisplayMode};
}

const config = (await load('core/config/default-config.js')).default;
const {LighthouseError, UIStrings} = await load('core/lib/lh-error.js');
const errors = {};
for (const [code, {message, lhrRuntimeError}] of Object.entries(LighthouseError.errors)) {
  const keys = Object.keys(UIStrings).filter(key => UIStrings[key] === message);
  if (keys.length !== 1) throw new Error(`${code} has ${keys.length} messages`);
  errors[code] = {message: `core/lib/lh-error.js | ${keys[0]}`, lhrRuntimeError: !!lhrRuntimeError};
}

const {stackPacksToInclude, getStackPacks} = await load('core/lib/stack-packs.js');
const stackPacks = stackPacksToInclude.map(({packId, requiredStacks}) => {
  const [detector, id] = requiredStacks[0].split(':');
  if (requiredStacks.length !== 1) throw new Error(`${packId} needs more than one stack`);
  return {stack: requiredStacks[0], pack: getStackPacks([{detector, id}])[0]};
});

// The table is not exported.
const source = fs.readFileSync(path.join(lighthouse, 'core/audits/seo/link-text.js'), 'utf8');
const table = source.match(/^const nonDescriptiveLinkTexts = (\{.*?^\});/ms)[1];
const linkTexts = Object.fromEntries(
  Object.entries(new Function(`return ${table}`)()).map(([lang, texts]) => [lang, [...texts]]));

const {isValidLang} = await load('third-party/axe/valid-langs.js');
const letters = 'abcdefghijklmnopqrstuvwxyz'.split('');
const langs = [];
const visit = (prefix, depth) => {
  for (const letter of letters) {
    const lang = prefix + letter;
    if (isValidLang(lang)) langs.push(lang);
    if (depth < 4) visit(lang, depth + 1);
  }
};
visit('', 1);
if (langs.some(lang => lang.length > 3)) throw new Error('a language code has more than 3 letters');

const report = {
  audits,
  categories: config.categories,
  groups: config.groups,
  errors,
  stackPacks,
  linkTexts,
};
process.stdout.write(JSON.stringify({report, langs}));
