import assert from 'node:assert/strict';
import test from 'node:test';
import { parse } from '../ui/js/markdown.js';

const paragraph = (text) => ({ type: 'paragraph', children: [{ type: 'text', text }] });
const bullets = (...items) => ({ type: 'list', ordered: false, start: null, items });

test('blank lines continue a list item only when the next text is indented', () => {
  assert.deepEqual(parse('- first\n\n \t\n  another paragraph\n\n  - nested\n\n- second\n\noutside'), [
    bullets([paragraph('first'), paragraph('another paragraph'), bullets([paragraph('nested')])], [paragraph('second')]),
    paragraph('outside'),
  ]);
  assert.deepEqual(parse('1. one\n\n- two\n\n\n'), [
    { type: 'list', ordered: true, start: 1, items: [[paragraph('one')]] }, bullets([paragraph('two')]),
  ]);
});

test('preserves loose list item order and fenced-code blank lines', () => {
  const names = Array.from({ length: 2000 }, (_, i) => `Step ${i}`);
  assert.deepEqual(parse(names.map((s) => '- ' + s).join('\n\n')), [bullets(...names.map((s) => [paragraph(s)]))]);
  assert.deepEqual(parse('- sample\n  ~~~\n  a\n\n\n  b\n  ~~~'), [
    bullets([paragraph('sample'), { type: 'code', lang: '', text: 'a\n\n\nb' }]),
  ]);
});
