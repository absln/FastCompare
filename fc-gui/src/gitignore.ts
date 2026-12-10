/**
 * A small gitignore matcher for the directory filter.
 *
 * Semantics follow git: every pattern excludes unless prefixed with `!`,
 * `#` starts a comment, a leading `/` anchors to the root, a trailing `/`
 * only matches folders, `**` crosses folders, a pattern without a slash
 * matches at any depth, and the last matching rule wins.
 */

export interface IgnoreRule {
  re: RegExp;
  negate: boolean;
  dirOnly: boolean;
}

function patternBody(pattern: string): string {
  let body = "";
  for (let i = 0; i < pattern.length; i++) {
    const c = pattern[i];
    if (c === "*") {
      if (pattern[i + 1] === "*") {
        i += 1;
        if (pattern[i + 1] === "/") {
          i += 1;
          body += "(?:.*/)?";
        } else {
          body += ".*";
        }
      } else {
        body += "[^/]*";
      }
    } else if (c === "?") {
      body += "[^/]";
    } else if ("\\^$.[]{}()+|".includes(c)) {
      body += `\\${c}`;
    } else {
      body += c;
    }
  }
  return body;
}

export function parseIgnoreRules(text: string): IgnoreRule[] {
  const rules: IgnoreRule[] = [];
  for (const line of text.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed || trimmed.startsWith("#")) continue;
    for (const raw of trimmed.split(/\s+/)) {
      const negate = raw.startsWith("!") && raw.length > 1;
      let pattern = negate ? raw.slice(1) : raw;
      const dirOnly = pattern.endsWith("/");
      if (dirOnly) pattern = pattern.slice(0, -1);
      if (!pattern) continue;
      const anchored = pattern.startsWith("/");
      if (anchored) pattern = pattern.slice(1);
      const hasSlash = pattern.includes("/");
      // Git matches a bare name at every depth, not only at the root.
      const head = !anchored && !hasSlash ? "(?:.*/)?" : "";
      const tail = dirOnly ? "(?:/.*)?$" : "$";
      rules.push({
        re: new RegExp(`^${head}${patternBody(pattern)}${tail}`),
        negate,
        dirOnly,
      });
    }
  }
  return rules;
}

export function isIgnored(rules: IgnoreRule[], rel: string, isDir: boolean): boolean {
  let hide = false;
  for (const rule of rules) {
    if (rule.dirOnly && !isDir) continue;
    if (rule.re.test(rel)) hide = !rule.negate;
  }
  return hide;
}
