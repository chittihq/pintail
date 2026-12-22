/// Reading the suites from GitHub.
///
/// The listing goes through `api.github.com`, which allows an address sixty
/// anonymous requests an hour. A hosted runner shares its address with other
/// people's jobs, so a night's replay often found the hour already spent and
/// failed with a 403 before it ran a statement. With a token the allowance is
/// the token's own.
const API = 'https://api.github.com/'

/// The headers one request carries. The token goes to the API and nowhere
/// else: the files themselves come from another host, which needs none.
export function requestHeaders(url: string, token: string | undefined): Record<string, string> {
  const headers: Record<string, string> = { 'user-agent': 'pintail-mtr' }
  if (token && url.startsWith(API)) headers.authorization = `Bearer ${token}`
  return headers
}

/// What went wrong with a refused request, naming a spent allowance as such.
export function refusal(url: string, response: Response): string {
  const spent = response.headers.get('x-ratelimit-remaining') === '0'
  if (!spent) return `${url} → ${response.status}`
  const reset = Number(response.headers.get('x-ratelimit-reset') ?? 0)
  const until = reset > 0 ? ` until ${new Date(reset * 1000).toISOString()}` : ''
  return `${url} → ${response.status}: this address has spent its GitHub API allowance${until}; set GITHUB_TOKEN`
}

export async function fetchText(url: string): Promise<string> {
  const response = await fetch(url, { headers: requestHeaders(url, process.env.GITHUB_TOKEN) })
  if (!response.ok) throw new Error(refusal(url, response))
  return response.text()
}
