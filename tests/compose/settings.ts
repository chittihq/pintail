// Every setting the documentation names has to reach the server through the
// shipped docker-compose.yml: compose passes on only the variables the file
// lists, so one it misses does nothing and says nothing.
import { readdirSync, readFileSync } from 'node:fs'
import { join } from 'node:path'

/// Documented variables the compose file leaves out on purpose, and why.
export const LEFT_OUT: Record<string, RegExp> = {
  'names the measurement and comparison switches of docs/development.md':
    /^PINTAIL_(DISABLE_\w+|INLINE_STATEMENTS|SMALL_READS|SIMD|SCAN_THREADS|PLAN_CACHE(_BYTES|_ENTRIES)?|MEMTABLE_KB|COMPACTION_(INPUT|OUTPUT)_ROWS)$/,
  'writes profiles and traces for debugging': /^PINTAIL_(PROFILE|QUERY_TRACE(_JSON)?)$/,
  'is read by tests only': /^PINTAIL_(CDC_SIM_\w+|KERNEL_DIFF_\w+)$/,
  'points Google sign-in at a stand-in for tests': /^PINTAIL_GOOGLE_(AUTH|TOKEN|USERINFO)_URL$/,
  'has no effect under the descriptor limit the file sets': /^PINTAIL_KEEP_OPEN_FILE_LIMIT$/,
}

function files(directory: string, suffix: string, deep: boolean): string[] {
  return readdirSync(directory, { withFileTypes: true }).flatMap((entry) => {
    const path = join(directory, entry.name)
    if (entry.isDirectory()) return deep ? files(path, suffix, deep) : []
    return entry.name.endsWith(suffix) ? [path] : []
  })
}

/// The variables the compose file hands to the container.
export function passedThrough(repository: string): string[] {
  return [...readFileSync(join(repository, 'docker-compose.yml'), 'utf8').matchAll(/^ {6}(PINTAIL_[A-Z0-9_]+):/gm)].map(([, name]) => name!)
}

/// Those it hands on only when they are set.
export function optional(repository: string): string[] {
  return [...readFileSync(join(repository, 'docker-compose.yml'), 'utf8').matchAll(/^ {6}(PINTAIL_[A-Z0-9_]+):$/gm)].map(([, name]) => name!)
}

/// What is wrong between the documentation, the server and the compose file.
export function missingSettings(repository: string): string[] {
  const documents = [join(repository, 'README.md'), join(repository, 'CHANGELOG.md'), ...files(join(repository, 'docs'), '.md', false)]
  const documented = new Set(documents.flatMap((path) => readFileSync(path, 'utf8').match(/PINTAIL_[A-Z0-9_]*[A-Z0-9]/g) ?? []))
  const sources = readdirSync(join(repository, 'crates')).flatMap((name) => files(join(repository, 'crates', name, 'src'), '.rs', true))
  const read = new Set(sources.flatMap((path) => [...readFileSync(path, 'utf8').matchAll(/"(PINTAIL_[A-Z0-9_]*[A-Z0-9])"/g)].map(([, name]) => name!)))
  const passed = new Set(passedThrough(repository))
  const left = (name: string) => Object.values(LEFT_OUT).some((pattern) => pattern.test(name))
  return [
    ...[...documented].filter((name) => read.has(name) && !passed.has(name) && !left(name))
      .map((name) => `${name} is documented and read by the server, but docker-compose.yml does not pass it on`),
    ...[...passed].filter((name) => !read.has(name)).map((name) => `docker-compose.yml passes ${name}, which the server does not read`),
    ...[...passed].filter(left).map((name) => `docker-compose.yml passes ${name}, which settings.ts says it leaves out`),
  ].sort()
}
