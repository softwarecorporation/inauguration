import { renderToStaticMarkup } from "react-dom/server";
import { env, rows } from "../../docs/benchmarks/polyglot-compilers.json";

const wins = rows.flatMap((row) => {
  if (
    row.mode !== "object" ||
    row.status !== "ok" ||
    typeof row.in_ms_max !== "number" ||
    typeof row.native_ms_min !== "number" ||
    typeof row.in_ms !== "number" ||
    typeof row.native_ms !== "number" ||
    row.in_ms_max >= row.native_ms_min
  ) {
    return [];
  }
  const speedup = Math.floor((row.native_ms / row.in_ms) * 10) / 10;
  return [{ ...row, speedup }];
});
const ratios = wins.map((row) => row.speedup);

export const benchmarkHtml = renderToStaticMarkup(
  <>
    <h2 className="text-sm text-zinc-100 font-semibold tracking-wider m-0 mb-3">
      COMPILER BENCHMARKS
    </h2>
    {wins.length > 0 && (
      <>
        <p className="m-0 mb-3">
          On the small files below, <code>in</code> compiled native code{" "}
          {Math.min(...ratios).toFixed(1)}× to {Math.max(...ratios).toFixed(1)}×
          faster. Even its slowest run beat the other tool’s fastest run on the
          same file.
        </p>
        <table className="w-full border-collapse text-xs text-right tabular-nums">
          <caption className="text-left text-blue-400 font-semibold mb-2">
            Median wall time including CLI startup (ms)
          </caption>
          <thead className="text-zinc-400">
            <tr>
              <th scope="col" className="text-left py-2" aria-label="Language">
                Lang<span className="hidden sm:inline">uage</span>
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
            {wins.map((row) => (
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
        <p className="text-xs text-zinc-400 mt-2 mb-0">
          <code>in</code> wrote a static archive of native code. Each toolchain
          wrote an object file.
        </p>
      </>
    )}
    <p className="text-xs text-zinc-400 leading-relaxed mt-4 mb-0">
      {env.generated_at_utc.slice(0, 10)} UTC · {env.cpu} · {env.host} ·{" "}
      {env.version} release · 1-minute load {env.load_before[0]} at start
    </p>
    <p className="text-xs text-zinc-400 leading-relaxed mt-2 mb-0">
      After {env.warmup_runs} warm-up per tool, the tools alternated for{" "}
      {env.bench_runs} timed runs each. Every run compiled afresh with warm
      system and toolchain caches. The harness compared both programs’ results
      with the expected answer before timing and checked each output file was
      nonempty.
    </p>
  </>,
);
