import assert from 'node:assert/strict';
import test from 'node:test';
import { apply, pendingApprovals, replay, seal } from '../ui/js/model.js';

test('current metadata title takes precedence over historical opening title', () => {
  const opening = [{ type: 'session_start', seq: 1, title: 'Untitled session' }];
  assert.equal(replay({ title: 'Saved title' }, opening).meta.title, 'Saved title');
  assert.equal(replay({}, opening).meta.title, 'Untitled session');
});

test('historic approval rows expire when replay crosses a resume or a stored session is sealed', () => {
  const history = [{ type: 'user', seq: 1, text: 'Sample task' }, { type: 'approval', seq: 2, id: 1 }];
  for (const end of [seal, (m) => apply(m, { type: 'resumed', seq: 3 })]) {
    const model = replay({}, history);
    const old = model.approvals.get(1).row;
    assert.equal(pendingApprovals(model), 1);
    end(model);
    assert.equal(old.state, 'expired');
    assert.equal(model.approvals.size, 0);
    apply(model, { type: 'user', seq: 4, text: 'Continue' });
    assert.equal(pendingApprovals(model), 0);
  }
});
