/**
 * A deliberately small syntax highlighter for the text view.
 *
 * It is not a parser: comments, strings, numbers and a keyword list are enough
 * to make code readable in a diff, and it keeps every row cheap to render.
 */

export type LangKey =
  | "auto"
  | "plain"
  | "cpp"
  | "java"
  | "python"
  | "js"
  | "ts"
  | "rust"
  | "go"
  | "csharp"
  | "json"
  | "xml"
  | "shell"
  | "sql";

export const LANG_MENU: { key: LangKey; label: string }[] = [
  { key: "auto", label: "自动（按扩展名）" },
  { key: "plain", label: "纯文本" },
  { key: "cpp", label: "C / C++" },
  { key: "java", label: "Java" },
  { key: "python", label: "Python" },
  { key: "js", label: "JavaScript" },
  { key: "ts", label: "TypeScript" },
  { key: "rust", label: "Rust" },
  { key: "go", label: "Go" },
  { key: "csharp", label: "C#" },
  { key: "json", label: "JSON" },
  { key: "xml", label: "XML / HTML" },
  { key: "shell", label: "Shell" },
  { key: "sql", label: "SQL" },
];

const EXT: Record<string, LangKey> = {
  c: "cpp",
  cc: "cpp",
  cpp: "cpp",
  cxx: "cpp",
  h: "cpp",
  hh: "cpp",
  hpp: "cpp",
  hxx: "cpp",
  java: "java",
  py: "python",
  pyw: "python",
  js: "js",
  jsx: "js",
  mjs: "js",
  cjs: "js",
  ts: "ts",
  tsx: "ts",
  rs: "rust",
  go: "go",
  cs: "csharp",
  json: "json",
  jsonc: "json",
  xml: "xml",
  html: "xml",
  htm: "xml",
  vue: "xml",
  svg: "xml",
  sh: "shell",
  bash: "shell",
  zsh: "shell",
  ps1: "shell",
  sql: "sql",
};

export function langFromPath(path: string): LangKey {
  const ext = path.split(".").pop()?.toLowerCase() ?? "";
  return EXT[ext] ?? "plain";
}

const KW: Record<string, string[]> = {
  cpp: (
    "alignas alignof asm auto bool break case catch char class const constexpr continue " +
    "decltype default delete do double else enum explicit export extern false float for friend " +
    "goto if inline int long mutable namespace new noexcept nullptr operator private protected " +
    "public register reinterpret_cast return short signed sizeof static static_cast struct switch " +
    "template this throw true try typedef typeid typename union unsigned using virtual void volatile while"
  ).split(" "),
  java: (
    "abstract assert boolean break byte case catch char class const continue default do double else " +
    "enum extends final finally float for goto if implements import instanceof int interface long " +
    "native new package private protected public return short static strictfp super switch " +
    "synchronized this throw throws transient try var void volatile while true false null record"
  ).split(" "),
  python: (
    "and as assert async await break class continue def del elif else except False finally for from " +
    "global if import in is lambda None nonlocal not or pass raise return True try while with yield match case"
  ).split(" "),
  js: (
    "async await break case catch class const continue debugger default delete do else export extends " +
    "false finally for from function get if import in instanceof let new null of return set static " +
    "super switch this throw true try typeof undefined var void while with yield"
  ).split(" "),
  ts: (
    "abstract any as asserts async await boolean break case catch class const constructor continue " +
    "declare default delete do else enum export extends false finally for from function get if " +
    "implements import in infer instanceof interface is keyof let module namespace never new null " +
    "number object of private protected public readonly return set static string super switch symbol " +
    "this throw true try type typeof undefined unique unknown var void while yield"
  ).split(" "),
  rust: (
    "as async await break const continue crate dyn else enum extern false fn for if impl in let loop " +
    "match mod move mut pub ref return self Self static struct super trait true type unsafe use where while"
  ).split(" "),
  go: (
    "break case chan const continue default defer else fallthrough for func go goto if import interface " +
    "map package range return select struct switch type var true false nil"
  ).split(" "),
  csharp: (
    "abstract as async await base bool break byte case catch char checked class const continue decimal " +
    "default delegate do double else enum event explicit extern false finally fixed float for foreach " +
    "goto if implicit in int interface internal is lock long namespace new null object operator out " +
    "override params private protected public readonly ref return sbyte sealed short sizeof static " +
    "string struct switch this throw true try typeof uint ulong unchecked unsafe ushort using var void " +
    "volatile while yield record"
  ).split(" "),
  shell: (
    "if then else elif fi for while do done case esac function in return export local echo cd exit " +
    "set unset source alias break continue"
  ).split(" "),
  sql: (
    "select from where and or not insert into values update set delete join left right inner outer on " +
    "as group by order having limit offset union all create table alter drop index view distinct null " +
    "true false case when then else end"
  ).split(" "),
};

function keywordPattern(lang: LangKey): string {
  const words = KW[lang];
  if (!words?.length) return "";
  return `\\b(?:${words.join("|")})\\b`;
}

/** Order matters: comments and strings win over keywords inside them. */
function masterRule(lang: LangKey): RegExp {
  const comment =
    lang === "python" || lang === "shell"
      ? "#[^\\n]*"
      : lang === "xml"
        ? "<!--[\\s\\S]*?-->"
        : lang === "sql"
          ? "--[^\\n]*|/\\*[\\s\\S]*?\\*/"
          : "//[^\\n]*|/\\*[\\s\\S]*?\\*/";
  const string = "\"(?:\\\\.|[^\"\\\\])*\"|'(?:\\\\.|[^'\\\\])*'|`(?:\\\\.|[^`\\\\])*`";
  const kw = keywordPattern(lang);
  const number = "\\b\\d[\\w.]*\\b";
  // A preprocessor line is one keyword-like run at the start of the line.
  const pre =
    lang === "cpp" || lang === "csharp" ? "|(^[ \\t]*#[A-Za-z]+)" : "";
  return new RegExp(
    `(${comment})|(${string})|(${number})${kw ? `|(${kw})` : ""}${pre}`,
    lang === "sql" ? "gi" : "g",
  );
}

export interface Token {
  text: string;
  cls: "" | "com" | "str" | "num" | "kw";
}

const CACHE = new Map<string, Token[]>();

export function tokenize(text: string, lang: LangKey): Token[] {
  if (!text) return [];
  if (lang === "plain" || lang === "auto") return [{ text, cls: "" }];
  const cacheKey = `${lang}\u0000${text}`;
  const cached = CACHE.get(cacheKey);
  if (cached) return cached;

  const out: Token[] = [];
  const re = masterRule(lang);
  let last = 0;
  let match: RegExpExecArray | null;
  while ((match = re.exec(text)) !== null) {
    if (match.index > last) out.push({ text: text.slice(last, match.index), cls: "" });
    const cls: Token["cls"] = match[1]
      ? "com"
      : match[2]
        ? "str"
        : match[3]
          ? "num"
          : "kw";
    out.push({ text: match[0], cls });
    last = match.index + match[0].length;
  }
  if (last < text.length) out.push({ text: text.slice(last), cls: "" });

  // A line can appear many times while scrolling; keep the cache bounded.
  if (CACHE.size > 8000) CACHE.clear();
  CACHE.set(cacheKey, out);
  return out;
}
