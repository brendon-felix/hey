import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import { mentionAt, mentionChoices, replaceMention } from './mentions';

test('mentions match hey boundaries and replace the whole token without losing adjacent prose', () => {
  assert.equal(mentionAt('mail@example.org', 10), undefined);
  assert.equal(mentionAt('Use @', 5)?.query, '');
  const text = 'Use (@thread:older), please';
  const mention = mentionAt(text, 'Use (@thread:ol'.length)!;
  assert.equal(mention.query, 'thread:ol');
  assert.equal(replaceMention(text, mention, '@thread:new').text, 'Use (@thread:new), please');
  const quoted = 'See @"shared:notes/With spaces.md" next';
  assert.equal(mentionAt(quoted, quoted.indexOf('" next') + 1)?.query, 'shared:notes/With spaces.md');
});

test('categories filter host catalogs and shared paths with spaces quote the full reference', () => {
  const skills = [{ name: 'review', description: 'Inspect changes' }];
  const threads = [{ id: 'one', title: 'Release notes', archived: true }];
  const shared = ['docs/Quick Start.md'];
  assert.equal(mentionChoices('', skills, threads, shared)[0].kind, 'local');
  assert.equal(mentionChoices('skill:inspec', skills, threads, shared)[0].value, '@skill:review');
  assert.equal(mentionChoices('thread:release', skills, threads, shared)[0].value, '@thread:one');
  assert.equal(mentionChoices('shared:quick', skills, threads, shared)[0].value, '@"shared:docs/Quick Start.md"');
  assert.equal(replaceMention('@', mentionAt('@', 1)!, '@thread:', true).text, '@thread:');
});
