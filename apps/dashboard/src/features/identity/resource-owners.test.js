import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { ownerName } from './resource-owners.js';

test('owner labels distinguish personal and shared access without exposing internal ids', () => {
  const accounts = [
    { id: 'default', name: 'admin', personal: false },
    { id: 'u-abc', name: 'alice', personal: true },
    { id: 'old', name: 'lab', personal: false },
  ];
  const label = id => ownerName(accounts, id, key => key);
  assert.equal(label('default'), 'admin');
  assert.equal(label('u-abc'), 'alice');
  assert.equal(label('old'), 'Shared account · lab');
  assert.equal(label('u-unknown'), '—');
});

test('cluster and access screens use account terminology in every language', () => {
  for (const language of ['ko', 'ja', 'zh-CN']) {
    const messages = JSON.parse(readFileSync(new URL(`../../locales/${language}.json`, import.meta.url)));
    for (const key of ['Resource owner', 'Console user', 'No managed VKS clusters yet.',
      'This account cannot create clusters.', 'You have reached your cluster limit.',
      'Waiting for VKS worker approval', 'Shared Kubernetes access is not configured.',
      'Pod internet control is not configured.', 'Shared account not found.',
      'Use a valid shared account, username, and password.']) {
      assert.ok(messages[key], `${language} / ${key}`);
    }
    assert.doesNotMatch(JSON.stringify(messages), /\bprojects?\b|프로젝트|プロジェクト|项目/i);
  }
});
