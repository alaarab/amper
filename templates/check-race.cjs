// Run the browser starter's module with a deterministic frame clock and canvas.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const html = fs.readFileSync(__dirname + "/multiplayer/index.html", "utf8");
const source = html.split('<script type="module">')[1].split("</script>")[0];
const AsyncFunction = (async () => {}).constructor;
async function race(x, z, target, frames, delay = null, expected = /Rin wins/, missing) {
  let frame, star, press;
  const goal = {};
  const ctx = new Proxy({
    fillText(_, x, y) { star = [(x-380)/40, (y-395)/40]; },
  }, {get: (obj, key) => obj[key] ?? (() => {})});
  const scene = {finish:{transform:{translation:[x,0,z]}}};
  if (missing === "finish") delete scene.finish;
  const palette = JSON.parse(fs.readFileSync(__dirname+"/multiplayer/assets/court.json"));
  if (missing === "water") delete palette.water;
  const fetch = path => Promise.resolve({json: () => path.startsWith("scenes") ? scene :
    path.includes("theme") ? JSON.parse(fs.readFileSync(__dirname+"/shared/"+path)) : palette});
  const document = {querySelector: key => key === "#goal" ? goal : {getContext:()=>ctx}};
  await new AsyncFunction("bind","fetch","document","requestAnimationFrame","Audio",
    "let onkeydown,onkeyup,onblur;\n"+source+"\nbind(onkeydown);")(
    fn=>press=key=>fn({key}),fetch,document,cb=>frame=cb,class {play(){return Promise.resolve()}});
  if (missing) {
    assert.match(goal.textContent, expected);
    assert.equal(frame, undefined);
    return;
  }
  if(delay===null){
    press("a");
    for(let i=0;i<=frames;i++) frame(i*50);
  }else{
    press("j");
    frame(0);
    frame(delay);
    press("d");
    if(delay<20) frame(20);
    // The last frame covers ticks 47 through 49.
    for(let i=1;i<=16;i++) frame(20+i*50);
  }
  assert.deepEqual(star,target);
  assert.match(goal.textContent,expected);
}
(async()=>{
  await race(0,0,[0,0],0,0,/assets\/court.json.*water/, "water");
  await race(0,0,[0,0],0,0,/scenes\/main.json.*finish/, "finish");
  await race(0,0,[0,0],0,0);
  await race(0,0,[0,0],0,17,/Draw/);
  await race(0,0,[0,0],0,37,/Kai wins/);
  await race(0,8,[0,8],1200,null,/Time up/);
  await race(-10,0.49,[-8,0],59);
  await race(-3.5,-0.5,[-3,0],6);
})();
