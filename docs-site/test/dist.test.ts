import { afterAll, expect, test } from "bun:test";
import { cp, mkdtemp, readFile, rm, symlink } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { env, rows } from "../../docs/benchmarks/polyglot-compilers.json";
import { buildSite } from "../src/build";

const outDir = await mkdtemp(join(tmpdir(), "inauguration-docs-dist-"));

afterAll(async () => {
  await rm(outDir, { recursive: true, force: true });
});

await buildSite({ outDir });

const homepage = await readFile(join(outDir, "index.html"), "utf8");
const docsPage = await readFile(
  join(outDir, "docs", "in-language.html"),
  "utf8",
);
const languagesPage = await readFile(
  join(outDir, "docs", "languages.html"),
  "utf8",
);
const favicon = await readFile(join(outDir, "static", "favicon.svg"), "utf8");
const splash = await readFile(join(outDir, "static", "splash.js"), "utf8");
const unocss = await readFile(
  join(outDir, "static", "vendor", "unocss.js"),
  "utf8",
);
const notFound = await readFile(join(outDir, "404.html"), "utf8");

test("homepage is moonshine landing HTML with softwarecorporation GitHub links", () => {
  expect(homepage).toContain("<!DOCTYPE html>");
  expect(homepage).toContain('<html lang="en">');
  expect(homepage).toContain('<meta charset="utf-8">');
  expect(homepage).toContain(
    '<meta name="viewport" content="width=device-width, initial-scale=1">',
  );
  expect(homepage).toContain("html, body { margin: 0; }");
  expect(homepage).toContain("/static/vendor/unocss.js");
  expect(homepage).toContain('href="/static/page-switcher.css"');
  expect(homepage).toContain('src="/static/page-switcher.js" defer');
  expect(homepage).toContain("DOCUMENTATION DIRECTORY");
  expect(homepage).not.toContain(
    "THE STACK: INLANG + CREPUSCULARITYNative compiler pipeline",
  );
  expect(homepage).toContain("flex-1 max-w-2xl flex flex-col");
  expect(homepage).toContain(
    "https://github.com/softwarecorporation/inauguration",
  );
  expect(homepage).not.toContain(
    "https://github.com/semitechnological/inauguration",
  );
});

test("homepage shows only correct native-code wins with disjoint ranges", async () => {
  const matrix = Bun.file(
    join(outDir, "docs/benchmarks/polyglot-compilers.json"),
  );
  expect(await matrix.json()).toMatchObject({ env, rows });
  const cells: string[] = [];
  new HTMLRewriter()
    .on("#benchmarks tbody tr > *", {
      element() {
        cells.push("");
      },
      text(chunk) {
        cells[cells.length - 1] += chunk.text;
      },
    })
    .transform(homepage);

  const wins = rows.filter(
    (r) =>
      r.mode === "object" &&
      r.status === "ok" &&
      r.native_answer === r.expected &&
      r.in_answer === r.expected &&
      r.in_samples_ms &&
      r.native_samples_ms &&
      Math.max(...r.in_samples_ms) < Math.min(...r.native_samples_ms),
  );
  expect(cells).toHaveLength(wins.length * 5);
  for (const row of wins) {
    if (row.native_ms === undefined || row.in_ms === undefined) {
      throw new Error(`Missing median for ${row.language}`);
    }
    const index = cells.indexOf(row.language);
    expect(cells.slice(index, index + 4)).toEqual([
      row.language,
      row.compiler,
      String(row.native_ms),
      String(row.in_ms),
    ]);
    const speedup = Number.parseFloat(cells[index + 4]);
    expect(speedup).toBeLessThanOrEqual(row.native_ms / row.in_ms);
    expect(speedup + 0.1).toBeGreaterThan(row.native_ms / row.in_ms);
  }
  expect(homepage).toContain(env.generated_at_utc.slice(0, 10));
  expect(homepage).toContain(env.cpu);
  expect(homepage).toContain(env.host);
  expect(homepage).toContain(env.version);
});

test("a skipped compiler still typechecks and preserves the full Linux host", async () => {
  const root = join(outDir, "skipped-compiler");
  const site = join(root, "docs-site");
  const source = join(import.meta.dir, "..");
  const host = "Linux-6.8.0-45-generic-x86_64-with-glibc2.39";
  const skipped = {
    language: "Swift",
    compiler: "swiftc",
    mode: "object",
    status: "skipped",
    expected: "42",
  };
  await Bun.write(
    join(root, "docs/benchmarks/polyglot-compilers.json"),
    JSON.stringify({
      env: { ...env, host },
      rows: [
        ...rows.filter((row) => row.language !== skipped.language),
        skipped,
      ],
    }),
  );
  // TypeScript infers the row union from the JSON file at import time.
  for (const path of ["src", "test/dist.test.ts", "tsconfig.json"]) {
    await cp(join(source, path), join(site, path), { recursive: true });
  }
  await symlink(
    join(source, "node_modules"),
    join(site, "node_modules"),
    "junction",
  );
  await Bun.$`${process.execPath} node_modules/typescript/bin/tsc --noEmit`.cwd(
    site,
  );
  const { benchmarkHtml } = await import(join(site, "src/benchmarks.tsx"));
  expect(benchmarkHtml).toContain(host);
  expect(benchmarkHtml).not.toContain(skipped.compiler);
}, 30_000);

test("docs HTML is generated documentation, not the homepage", () => {
  expect(docsPage).toContain("<!DOCTYPE html>");
  expect(docsPage).toContain("doc-shell");
  expect(docsPage).toContain("inlang");
  expect(docsPage).not.toBe(homepage);
  expect(docsPage).not.toContain('data-moonshine-app="index"');
  expect(docsPage).not.toContain("DOCUMENTATION DIRECTORY");
  expect(languagesPage).toContain("doc-shell");
  expect(languagesPage).not.toBe(homepage);
});

test("changelog is generated docs HTML and linked from the homepage", async () => {
  const changelog = await readFile(
    join(outDir, "docs", "changelog.html"),
    "utf8",
  );
  expect(changelog).toContain("doc-shell");
  expect(changelog).toContain("0.9.8");
  expect(changelog).toContain("0.9.7");
  expect(changelog).toContain("dual-emit");
  expect(changelog).toContain("remove_dead_functions");
  expect(changelog).toContain("Changelog");
  expect(changelog).toContain("doc-nav-section");
  expect(changelog).toContain("Project");
  expect(changelog).not.toBe(homepage);
  expect(homepage).toContain("./docs/changelog.html");
  expect(homepage).toContain("Changelog");
});

test("static assets are real files, not homepage HTML", async () => {
  expect(favicon).toContain("<svg");
  expect(favicon).not.toContain("<!DOCTYPE html>");
  expect(favicon).not.toBe(homepage);
  expect(splash.startsWith("<!DOCTYPE html>")).toBe(false);
  expect(splash).not.toBe(homepage);
  expect(unocss.startsWith("<!DOCTYPE html>")).toBe(false);
  expect(unocss).not.toBe(homepage);
  for (const asset of ["page-switcher.css", "page-switcher.js"]) {
    const content = await readFile(join(outDir, "static", asset), "utf8");
    expect(content.length).toBeGreaterThan(0);
    expect(content.startsWith("<!DOCTYPE html>")).toBe(false);
  }
});

test("unknown paths are not SPA-rewritten to the homepage", async () => {
  const redirects = Bun.file(join(outDir, "_redirects"));
  if (await redirects.exists()) {
    const text = await redirects.text();
    expect(text).not.toMatch(/\/\*\s+\/index\.html\s+200/);
  }
  expect(notFound).toContain("Not Found");
  expect(notFound).not.toBe(homepage);
  expect(notFound).not.toContain("DOCUMENTATION DIRECTORY");
});
