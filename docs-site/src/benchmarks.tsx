import { renderToStaticMarkup } from "react-dom/server";
import { env, rows } from "../../docs/benchmarks/polyglot-compilers.json";

const wins = rows
  .filter((row) => row.native_ok && row.in_ok && row.in_ms < row.native_ms)
  .map((row) => ({
    ...row,
    mode: row.compiler === "ldc2" ? "noOutput" : row.mode,
    speedup: Math.floor((row.native_ms / row.in_ms) * 10) / 10,
  }));
const objects = wins
  .filter((row) => row.mode === "object")
  .map((row) => row.speedup);
const groups = {
  object: "Object file",
  bytecode: "Bytecode",
  syntax: "Syntax check",
  typecheck: "Type check",
  noOutput: "Compilation with output disabled",
};

export const benchmarkHtml = renderToStaticMarkup(
  <>
    <h2 className="text-sm text-zinc-100 font-semibold tracking-wider m-0 mb-3">
      COMPILER BENCHMARKS
    </h2>
    <p className="m-0 mb-2">
      Where <code>in compile --target native</code> took less time on the same
      small source file. These timings include startup, not program execution.
    </p>
    <p className="text-xs text-zinc-400 leading-relaxed m-0">
      Historical preview · {env.generated_at_utc.slice(0, 10)} UTC · {env.cpu} ·{" "}
      {env.host_os} {env.host_kernel} · in debug (version unrecorded)
      <br />
      Median wall time in milliseconds · {env.bench_runs} runs per tool after{" "}
      {env.warmup_runs} warm-up. Cached results could be reused. Outputs were
      not verified.
    </p>
    {objects.length > 0 && (
      <p className="mt-4 mb-0 text-zinc-100">
        Against tools producing object files, <code>in</code> was{" "}
        {Math.min(...objects).toFixed(1)}× to {Math.max(...objects).toFixed(1)}×
        faster.
      </p>
    )}
    {Object.entries(groups).map(([mode, title]) => {
      const group = wins.filter((row) => row.mode === mode);
      if (!group.length) return null;
      return (
        <div key={mode}>
          <table className="w-full border-collapse text-xs text-right mt-6 tabular-nums">
            <caption className="text-left text-blue-400 font-semibold tracking-wide mb-2">
              {title} vs. <code>in</code> executable
            </caption>
            <colgroup>
              <col className="w-[28%] sm:w-1/5" />
              <col className="w-[17%] sm:w-1/5" />
              <col className="w-[21%] sm:w-1/5" />
              <col className="w-[17%] sm:w-1/5" />
              <col />
            </colgroup>
            <thead className="text-zinc-400">
              <tr>
                <th scope="col" className="text-left py-2">
                  Language
                </th>
                <th scope="col" className="text-left">
                  Tool
                </th>
                <th scope="col">Tool ms</th>
                <th scope="col">in ms</th>
                <th scope="col" className="text-blue-400">
                  Faster
                </th>
              </tr>
            </thead>
            <tbody>
              {group.map((row) => (
                <tr key={row.language} className="border-t border-zinc-800">
                  <th scope="row" className="text-left py-2 font-normal">
                    {row.language}
                  </th>
                  <td className="text-left text-zinc-400">{row.compiler}</td>
                  <td>{row.native_ms}</td>
                  <td>{row.in_ms}</td>
                  <td className="text-blue-400 font-semibold">
                    {row.speedup.toFixed(1)}×
                    <span className="hidden sm:inline"> faster</span>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
          {mode === "object" && (
            <p className="text-xs text-zinc-400 mt-2 mb-0">
              The toolchains targeted object files while <code>in</code>{" "}
              targeted an executable.
            </p>
          )}
        </div>
      );
    })}
  </>,
);
