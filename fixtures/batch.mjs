// Run the extension worker's queue with simulated downloads, without browser permissions.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
const read = file => readFileSync(new URL('../extension/' + file, import.meta.url), 'utf8');
const worker = read('background.js');
const section = (start, end) => worker.slice(worker.indexOf(start), worker.indexOf(end, worker.indexOf(start)));
const api = vm.runInNewContext(read('shared.js') + '\n' +
  section('async function takePicked', 'async function saveAll') +
  section('async function saveAll', '// `route`') +
  '\n({saveAll, takePicked, handle:LodiShared.handle})', {
    chrome: { tabs: { sendMessage: async (_, __, {frameId}) => [{url: String(frameId)}] } },
    save: async (_, item) => {
      peak = Math.max(peak, ++active);
      await new Promise(done => setTimeout(done, 5));
      active--;
      if (item.id === 2) throw new Error('simulated failure');
      return {ok:true, id:item.id};
    }
  });
let active = 0, peak = 0;
assert.equal(api.handle('/stories/example.user/123'), 'example.user');
assert.equal(api.handle('/stories/123/456'), '');
assert.equal(api.handle('/stories/highlights/123'), '');
assert.equal((await api.takePicked(1,[3,1,2])).map(i => i.frameId).join(','), '3,1,2');
for (const kind of ['image','video']) {
  peak = 0;
  const items = Array.from({length:18}, (_,id) => ({kind,id,url:'https://example.test/'+id}));
  const result = await api.saveAll(1, items, items.map(() => null), () => {});
  assert.equal(result.ok, 17);
  assert.equal(result.bad, 1);
  assert.equal(result.results[17].id, 17);
  assert.equal(peak, kind === 'image' ? 6 : 4);
}
console.log('Batch and handle checks passed');
