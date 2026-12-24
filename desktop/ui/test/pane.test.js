import assert from 'node:assert/strict'
import { test } from 'node:test'

import { mayOpen } from '../pane.js'

test('only the pages Claude Code signs in at are opened', () => {
  for (const link of [
    'https://claude.ai/oauth/authorize?code=true',
    'https://claude.com/cai/oauth/authorize?code=true',
    'https://platform.claude.com/oauth/code/callback',
    'https://console.anthropic.com/settings',
  ])
    assert.equal(mayOpen(link), true, link)
  for (const link of [
    'http://claude.ai/',
    'https://claude.ai.evil.com/',
    'https://evilclaude.com/',
    'https://notanthropic.com/',
    'https://claude.ai@evil.com/',
    'https://user@claude.ai/',
    'https://claude.ai:8443/',
    'file:///etc/passwd',
    'javascript:alert(1)',
    'claude.ai',
    '',
  ])
    assert.equal(mayOpen(link), false, link)
})
