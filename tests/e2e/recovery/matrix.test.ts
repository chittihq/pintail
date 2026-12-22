import { expect, test } from 'bun:test'
import { cells, slugOf, stage } from './scenarios/matrix'

const factors = [['first', 'forced', 'partial', 'resync'], ['int', 'comp', 'text', 'nokey'], ['cdc', 'poll'],
  ['read', 'chunk', 'whole', 'handoff', 'final'], ['error', 'panic', 'kill', 'lost'], ['ins', 'upd', 'del', 'addcol', 'dropcol', 'droptab']]

test('every pair of factor values that can happen is in a cell', () => {
  const missing: string[] = []
  factors.forEach((left, i) => factors.slice(i + 1).forEach((right, offset) => {
    const j = i + 1 + offset
    for (const a of left) for (const b of right) {
      if (a === 'final' && b === 'lost') continue
      if (!cells.some(cell => cell[i] === a && cell[j] === b)) missing.push(`${a} with ${b}`)
    }
  }))
  expect(missing).toEqual([])
})

test('no cell is impossible, repeated or too long for a schema name', () => {
  expect(cells.filter(cell => cell[3] === 'final' && cell[4] === 'lost')).toEqual([])
  // A cut in a polling handoff has no named moment yet.
  expect(cells.filter(cell => cell[2] === 'poll' && cell[3] === 'handoff' && cell[4] === 'lost')).toEqual([])
  expect(new Set(cells.map(slugOf)).size).toBe(cells.length)
  for (const cell of cells) expect(`rec_${slugOf(cell)}_123456`.length).toBeLessThanOrEqual(64)
})

test('the stage runs cells that exist, and every kind, key, place and way to end', () => {
  const chosen = cells.filter(cell => stage.includes(slugOf(cell)))
  expect(chosen.length).toBe(stage.length)
  for (const factor of [0, 1, 2, 3, 4]) expect(new Set(chosen.map(cell => cell[factor])).size).toBe(factors[factor].length)
})
