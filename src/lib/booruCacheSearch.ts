export const CACHE_TOKENS = ["cache:yes", "cache:no"] as const;
type CacheToken = typeof CACHE_TOKENS[number];

function cacheToken(word: string): CacheToken | undefined {
  return CACHE_TOKENS.find((token) => token === word.toLowerCase());
}

export function booruCacheSearch(search: string) {
  let cache: CacheToken | undefined;
  const words = search.trim().split(/\s+/).filter((word) => {
    const token = cacheToken(word);
    if (token) cache = token;
    return !token;
  });
  return { cache, terms: words.join(" ") };
}

export function setBooruCacheToken(search: string, token: CacheToken) {
  // Replace any earlier cache filter instead of appending a contradictory one.
  return [booruCacheSearch(search).terms, token].filter(Boolean).join(" ");
}

export function isBooruCacheToken(word: string): word is CacheToken {
  return CACHE_TOKENS.some((token) => token === word);
}

/** Search a few already-cached pages on explicit request, never a whole site. */
export async function findNextUncached(
  fetchNext: () => Promise<{ isError: boolean; hasNextPage: boolean; data?: { pages: { items: unknown[] }[] } }>,
  stillCurrent: () => boolean,
) {
  for (let i = 0; i < 5 && stillCurrent(); i++) {
    const result = await fetchNext();
    if (result.isError || !result.hasNextPage || result.data?.pages.at(-1)?.items.length) break;
  }
}
