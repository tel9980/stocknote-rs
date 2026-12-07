// End-to-end WASM smoke test — calls the raw ABI exactly as the browser demo will.
const fs = require('fs');

async function main() {
  const bytes = fs.readFileSync(process.env.WASM || '/root/.cargo/target/wasm32-unknown-unknown/release/review_engine_wasm.wasm');
  const mod = await WebAssembly.compile(bytes);
  const inst = await WebAssembly.instantiate(mod, {});
  const { memory, alloc, dealloc, review } = inst.exports;
  const mem = () => new Uint8Array(memory.buffer);

  // 1) tiny synthetic stock with 70 bars
  const bars = [];
  let seed = 424242 >>> 0;
  const rnd = () => { seed = (seed * 1664525 + 1013904223) >>> 0; return seed / 4294967296; };
  let px = 68;
  for (let i = 0; i < 70; i++) {
    const o = px;
    const trend = (rnd() - 0.45) * 0.006;
    const c = Math.max(1, o * (1 + trend));
    const h = Math.max(o, c) * (1 + rnd() * 0.01);
    const l = Math.min(o, c) * (1 - rnd() * 0.01);
    const v = Math.round(1000 + rnd() * 3000);
    bars.push({ d: `2026-${String(1 + Math.floor(i / 30)).padStart(2, '0')}-${String(1 + i % 30).padStart(2, '0')}`, o: +o.toFixed(2), h: +h.toFixed(2), l: +l.toFixed(2), c: +c.toFixed(2), v });
    px = c;
  }
  const input = {
    stocks: [{ code: '688008', name: '澜起科技', market: 'A', bars }],
    cfg: { s1: true, s2: true, s3: true, s4: true, volRatio: 1.2, rsiLow: 35, rsiHigh: 70, atrMax: 4.5 },
    now: '2026-12-05 07:00:00', date: '2026-12-05'
  };
  const json = JSON.stringify(input);
  const inBytes = new TextEncoder().encode(json);
  const p = alloc(inBytes.length);
  mem().set(inBytes, p);
  const packed = review(p, inBytes.length);
  const outPtr = Number(packed >> 32n);
  const outLen = Number(packed & 0xffffffffn);
  if (!outPtr || !outLen) throw new Error('review returned null');
  const out = new TextDecoder().decode(mem().slice(outPtr, outPtr + outLen));
  dealloc(p, inBytes.length);
  dealloc(outPtr, outLen);

  const result = JSON.parse(out);
  console.log('count:', result.count);
  console.log('row0:', JSON.stringify(result.rows[0]));
  console.log('report head:\n' + result.report.split('\n').slice(0, 6).join('\n'));
  if (result.count !== 1 || !result.report.includes('复盘报告')) throw new Error('smoke test failed');
  console.log('\n✅ WASM end-to-end smoke test PASSED');
}
main().catch(e => { console.error('❌', e); process.exit(1); });
