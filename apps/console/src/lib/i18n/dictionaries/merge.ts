type Dictionary = Record<string, string>

/**
 * Merge the per-domain dictionaries of one language into the single map that
 * `translateText()` reads.
 *
 * Every domain file shares one key space, so a key defined twice silently
 * renders whichever file is spread last. `scripts/i18n-check-dictionaries.ts`
 * rejects that in CI; this guard makes the same problem fail fast in
 * development and warn in production, so it cannot regress unnoticed.
 */
export function mergeDictionaries(
  language: string,
  dictionaries: Dictionary[],
): Dictionary {
  const merged: Dictionary = {}
  const duplicates = new Set<string>()

  for (const dictionary of dictionaries) {
    for (const [key, value] of Object.entries(dictionary)) {
      const existing = merged[key]

      if (existing === undefined) {
        merged[key] = value
        continue
      }

      if (existing !== value && !duplicates.has(key)) {
        duplicates.add(key)
        const message =
          `[i18n] ${language}: conflicting duplicate translation for ` +
          `${JSON.stringify(key)}. Keep one value across ` +
          `src/lib/i18n/dictionaries/${language}/*.ts.`
        if (import.meta.env.DEV) {
          throw new Error(message)
        }
        console.warn(message)
      }

      merged[key] = value
    }
  }

  return merged
}