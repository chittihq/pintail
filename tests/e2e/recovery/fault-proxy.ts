import { createConnection, createServer, type Socket } from 'node:net'

type Verdict = 'forward' | 'cut' | Promise<void>

/**
 * Stands between one mirrored database and its source, and shows a scenario
 * every statement at the moment it is executed. Unlike `SourceProxy` it follows
 * prepared statements to their executions, because the pages of one table's copy
 * share a statement, and it can slow a binary log down to a pace at which a
 * scenario can end the connection between two batches.
 */
export class FaultProxy {
  private sockets = new Set<Socket>()
  private blocked = false
  localPort = 0
  /** Sees every executed statement. `cut` drops all connections until `restore`; a promise holds this one. */
  onExecute: (sql: string) => Verdict = () => 'forward'
  /** Bytes of binary log handed over every 50 ms, while set. */
  streamPace?: number
  /** Binary log streams opened since the pace was set. */
  streams = 0
  /** Short looks at the log, which end with it: by the names of the transactions, or at an offset. */
  looks = { byName: 0, byOffset: 0 }
  /** While set, a stream that opens gets nothing until it resolves: the mirror stands still, its queries do not. */
  streamGate?: Promise<void>
  /** Streams that wait at the gate, or did. */
  heldStreams = 0
  /** Names that statements ask the server for and it is made not to know, as where it does not tell. */
  hidden: string[] = []
  /**
   * While set, each new connection goes to the next of these, as behind a
   * balancer. It has others to serve, so each sixth turn is followed by one of
   * theirs: a poll opens six or eight connections, and where nobody else came
   * it would ask the same one of two each time.
   */
  among: { host: string; port: number }[] = []
  /** To any of them, instead of by turns. */
  random = false
  private turn = 0
  /** How often a connection went to another of them than the one before it. */
  changes = 0
  private last?: string
  private server = createServer(client => {
    if (this.blocked) { client.destroy(); return }
    const next = this.random ? Math.floor(Math.random() * this.among.length) : (this.turn + Math.floor(this.turn++ / 6)) % this.among.length
    const { host, port } = this.among.length ? this.among[next] : { host: this.host, port: this.port }
    if (this.last !== undefined && this.last !== `${host}:${port}`) this.changes++
    this.last = `${host}:${port}`
    const upstream = createConnection({ host, port })
    this.sockets.add(client); this.sockets.add(upstream)
    let paced = false
    const dispose = () => { client.destroy(); upstream.destroy(); this.sockets.delete(client); this.sockets.delete(upstream) }
    for (const socket of [client, upstream]) { socket.on('error', dispose); socket.on('close', dispose) }
    let pending: Buffer = Buffer.alloc(0)
    let prepared = ''
    const statements = new Map<number, string>()
    const requests: Buffer[] = []
    let busy = false
    const pump = async () => {
      if (busy) return
      busy = true
      try {
        while (requests.length) {
          const frame = requests.shift()!
          const packet = frame.subarray(4)
          let sql: string | undefined
          // A command starts a packet sequence; COM_QUERY, COM_STMT_PREPARE and
          // COM_STMT_EXECUTE are the ones that name a statement.
          if (frame[3] === 0) {
            if (packet[0] === 0x03) sql = packet.subarray(1).toString('utf8')
            else if (packet[0] === 0x16) prepared = packet.subarray(1).toString('utf8')
            else if (packet[0] === 0x17) {
              const id = packet.readUInt32LE(1)
              // A statement is executed for the first time right after it is prepared.
              if (!statements.has(id)) statements.set(id, prepared)
              sql = statements.get(id)
            // A stream stays open for what comes. A short look at the log, which a copy takes too, ends with it and says so.
            } else if (packet[0] === 0x12 && !(packet.readUInt16LE(5) & 1) || packet[0] === 0x1e && !(packet.readUInt16LE(1) & 1)) {
              if (this.streamPace) { paced = true; this.streams++ }
              if (this.streamGate) { this.heldStreams++; await this.streamGate }
            } else if (packet[0] === 0x12) this.looks.byOffset++
            else if (packet[0] === 0x1e) this.looks.byName++
          }
          if (sql !== undefined) {
            for (const name of this.hidden) if (packet.includes(name)) packet.write('x'.repeat(name.length), packet.indexOf(name))
            const verdict = this.onExecute(sql)
            if (verdict === 'cut') { this.cut(); return }
            if (verdict !== 'forward') await verdict
          }
          if (!upstream.destroyed) upstream.write(frame)
        }
      } finally { busy = false }
    }
    client.on('data', data => {
      pending = Buffer.concat([pending, Buffer.isBuffer(data) ? data : Buffer.from(data)])
      while (pending.length >= 4) {
        const length = pending.readUIntLE(0, 3) + 4
        if (pending.length < length) break
        requests.push(pending.subarray(0, length))
        pending = pending.subarray(length)
      }
      void pump()
    })
    upstream.on('data', data => {
      const bytes = Buffer.isBuffer(data) ? data : Buffer.from(data)
      if (!paced || !this.streamPace) { if (!client.write(bytes)) { upstream.pause(); client.once('drain', () => upstream.resume()) } return }
      upstream.pause()
      let offset = 0
      const drip = () => {
        if (client.destroyed) return
        const pace = this.streamPace ?? bytes.length
        client.write(bytes.subarray(offset, offset + pace)); offset += pace
        if (offset < bytes.length) setTimeout(drip, 50)
        else setTimeout(() => upstream.resume(), 50)
      }
      drip()
    })
  })
  constructor(private host: string, private port: number) {}
  async start() {
    await new Promise<void>((resolve, reject) => { this.server.once('error', reject); this.server.listen(0, '127.0.0.1', resolve) })
    this.localPort = (this.server.address() as { port: number }).port
  }
  /** Drops every connection and refuses new ones until `restore`. */
  cut() { this.blocked = true; for (const socket of this.sockets) socket.destroy(); this.sockets.clear() }
  restore() { this.blocked = false }
  /** From here on the address leads to another server, as after a change of a name or of a balancer. */
  leadTo(host: string, port: number) { this.host = host; this.port = port; for (const socket of this.sockets) socket.destroy(); this.sockets.clear() }
  async close() { this.cut(); await new Promise<void>(resolve => this.server.close(() => resolve())) }
}
