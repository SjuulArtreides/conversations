import { parseExactPrQuery, prRefMatches } from "./prUrls";

export function privateSessionMatcher(query: string) {
  const pr = parseExactPrQuery(query);
  const terms = query.trim().toLowerCase().split(/\s+/).filter(Boolean);

  return (metadata: string, urls: readonly string[] = []): boolean => {
    if (
      pr &&
      urls.some((url) => {
        const linkedPr = parseExactPrQuery(url);
        return linkedPr && prRefMatches(pr, linkedPr);
      })
    ) {
      return true;
    }

    const text = (pr ? metadata : `${metadata} ${urls.join(" ")}`).toLowerCase();
    return terms.every((term) => text.includes(term));
  };
}
