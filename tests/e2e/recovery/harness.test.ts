import { expect, test } from 'bun:test'
import { retiredAsExpected, SOURCE_LACKS_TABLE, until } from './harness'

test('state waits enforce their deadline even when an operation never returns', async () => {
  await expect(until('stalled operation', () => new Promise<boolean>(() => {}), 20)).rejects.toThrow('exceeded deadline')
})

test('a retired table counts only by its name, its state and its exact reason', () => {
  const retired = { name: 'fresh_new', state: 'excluded', last_error: SOURCE_LACKS_TABLE }
  const live = { name: 'fresh', state: 'streaming' }
  expect(retiredAsExpected([live, retired], 'fresh_new')).toBe(true)
  // Absent from the list.
  expect(retiredAsExpected([live], 'fresh_new')).toBe(false)
  // Excluded for another reason.
  expect(retiredAsExpected([live, { ...retired, last_error: 'excluded by an operator' }], 'fresh_new')).toBe(false)
  // In another state.
  expect(retiredAsExpected([live, { ...retired, state: 'needs_resync' }], 'fresh_new')).toBe(false)
})
