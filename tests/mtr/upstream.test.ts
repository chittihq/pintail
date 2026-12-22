import { expect, test } from 'bun:test'
import { refusal, requestHeaders } from './upstream.ts'

const LISTING = 'https://api.github.com/repos/o/r/git/trees/abc'

test('the token goes to the API and to no other host', () => {
  expect(requestHeaders(LISTING, 'secret').authorization).toBe('Bearer secret')
  expect(requestHeaders('https://raw.githubusercontent.com/o/r/abc/x.test', 'secret').authorization).toBeUndefined()
  expect(requestHeaders('https://api.github.com.example/x', 'secret').authorization).toBeUndefined()
  expect(requestHeaders(LISTING, undefined).authorization).toBeUndefined()
  expect(requestHeaders(LISTING, '').authorization).toBeUndefined()
})

test('a spent allowance is told from any other refusal', () => {
  const spent = new Response('', { status: 403, headers: { 'x-ratelimit-remaining': '0', 'x-ratelimit-reset': '1700000000' } })
  expect(refusal(LISTING, spent)).toContain('allowance until 2023-11-14T22:13:20.000Z')
  expect(refusal(LISTING, new Response('', { status: 404 }))).toBe(`${LISTING} → 404`)
})
