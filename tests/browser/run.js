// 浏览器检查, 一条命令全跑: 编一份数据, 旧版、新版各开看板, 用真的浏览器(电脑 + 模拟手机)点一遍, 完了把看板关掉。
//   node tests/browser/run.js                  现在的代码, 和已经推送的那一版比, 全部跑一遍
//   node tests/browser/run.js --old=2d0b799    和指定的提交比(也可以给编译好的程序)
//   node tests/browser/run.js api all          只跑这几组: api all pages settling restart edge layout
//   node tests/browser/run.js --only=搜索 all   只做名字对得上的(正则; api all pages edge layout 认)
//   node tests/browser/run.js --stay           不检查, 只把两个看板开着自己点, 按 Ctrl+C 关掉
// 每组查什么、要装什么, 见 tests/browser/README.md。东西都放在 target/browser/ 里, 不进 git。
'use strict';
const { execFileSync, spawn } = require('child_process');
const fs = require('fs'), path = require('path'), kit = require('./kit.js'), fake = require('./fake.js');

const ROOT = path.resolve(__dirname, '../..'), WORK = path.join(ROOT, 'target', 'browser');
const at = (...names) => path.join(WORK, ...names);
const GROUPS = ['api', 'all', 'pages', 'settling', 'restart', 'edge', 'layout'];
const HOLD = 80;                   // 扣住最近这么多分钟的轮次, 检查的时候一批一批放; 要够各组用的
const BATCHES = 8;                 // "开着等结算"放几批
const HISTORY = 8;                 // 假接口有几个小时的历史

const { flags, rest } = kit.args();
const unknown = rest.filter((name) => !GROUPS.includes(name)).concat(Object.keys(flags).filter((name) => !['old', 'new', 'only', 'stay'].includes(name)));
if (unknown.length) { console.error('不认得: ' + unknown.join(' ') + '\n\n' + fs.readFileSync(__filename, 'utf8').split("'use strict'")[0].replace(/^\/\/ ?/gm, '')); process.exit(2); }
const wanted = (name) => !rest.length || rest.includes(name);

// ---------- 两个程序 ----------

const git = (...args) => execFileSync('git', args, { cwd: ROOT, stdio: ['ignore', 'pipe', 'pipe'] }).toString().trim();
const cargo = (folder, program, env) => {
  // 编译结果放在同一个 target/ 里, 依赖只用编一遍
  execFileSync('cargo', ['build', '--release', '--locked', '--target-dir', path.join(ROOT, 'target')], { cwd: folder, stdio: 'inherit', env: Object.assign({}, process.env, env) });
  fs.copyFileSync(path.join(ROOT, 'target', 'release', 'predict'), program);
  return program;
};
// 一个提交 -> 编译好的程序(编过的直接用)。源码另外取一份出来编, 不动现在的文件和 git 的状态
const ofCommit = (name) => {
  let commit;
  try { commit = git('rev-parse', '--verify', '--quiet', name + '^{commit}'); } catch (error) { console.error('没有这个提交, 也没有这个文件: ' + name); process.exit(2); }
  const program = at('predict_' + commit.slice(0, 7)), source = at('src_' + commit.slice(0, 7));
  if (fs.existsSync(program)) return program;
  console.log('编译 ' + commit.slice(0, 7) + ' …');
  fs.rmSync(source, { recursive: true, force: true });
  fs.mkdirSync(source, { recursive: true });
  execFileSync('sh', ['-c', 'git archive "$0" | tar -x -C "$1"', commit, source], { cwd: ROOT, stdio: 'inherit' });
  cargo(source, program, { PREDICT_COMMIT: commit });
  fs.rmSync(source, { recursive: true, force: true });
  return program;
};
const isProgram = (name) => typeof name === 'string' && fs.existsSync(name) && fs.statSync(name).isFile();
const pushed = () => { try { return git('rev-parse', '--abbrev-ref', '@{upstream}'); } catch (error) { return 'HEAD'; } };

// ---------- 看板和脚本 ----------

// 中途停掉也要收拾干净: 还在跑的脚本关掉, 抄出来的缓存删掉
const places = new Set(), children = new Set();
process.on('exit', () => {
  children.forEach((child) => child.kill());
  places.forEach((folder) => fs.rmSync(folder, { recursive: true, force: true }));
});
const place = (name) => { const folder = at(name); fs.rmSync(folder, { recursive: true, force: true }); places.add(folder); return folder; };
// 照编好的数据抄一份给一个看板用
const copy = (name) => {
  const folder = place(name);
  fs.cpSync(at('lab'), folder, { recursive: true });
  return folder;
};
const open = async (name, program, extra) => kit.board(program, copy(name), await kit.freePort(), extra);

const results = [];
// 跑一个检查脚本: 全部的字写进 logs/, 屏幕上只写没过的和最后那句合计
const script = (label, file, ...args) => new Promise((resolve) => {
  const began = Date.now(), lines = [], log = at('logs', label + '.log');
  const child = spawn(process.execPath, [path.join(__dirname, file)].concat(args.map(String), flags.only ? ['--only=' + flags.only] : []), { stdio: ['ignore', 'pipe', 'pipe'] });
  let text = '';
  for (const stream of [child.stdout, child.stderr]) stream.setEncoding('utf8').on('data', (part) => { text += part; });
  children.add(child);
  child.on('close', (code) => {
    children.delete(child);
    fs.writeFileSync(log, text);
    const seconds = Math.round((Date.now() - began) / 1000);
    let bad = false;
    for (const line of text.split('\n')) { if (/^✗/.test(line)) bad = true; else if (!/^ {4}/.test(line)) bad = false; if (bad) lines.push('   ' + line); }
    const total = text.trim().split('\n').pop();
    results.push({ label, ok: code === 0 });
    console.log(`${code === 0 ? '✓' : '✗'} ${code === 0 || code === 1 ? total : label + ': 脚本自己出错了, 见 ' + log} (${seconds} 秒)${lines.length ? '\n' + lines.join('\n') : ''}`);
    resolve();
  });
});

kit.run(async () => {
  const began = Date.now();
  fs.mkdirSync(at('logs'), { recursive: true });
  const older = isProgram(flags.old) ? path.resolve(flags.old) : ofCommit(flags.old || pushed());
  if (!flags.new) console.log('编译现在的代码 …');
  const program = isProgram(flags.new) ? path.resolve(flags.new) : flags.new ? ofCommit(flags.new) : cargo(ROOT, at('predict_now'));
  const version = (name) => execFileSync(name, ['-V']).toString().trim();
  console.log(`旧版: ${version(older)}\n新版: ${version(program)}`);
  const same = !flags.new && !isProgram(flags.old) && git('rev-parse', (flags.old || pushed()) + '^{commit}') === git('rev-parse', 'HEAD') && !git('status', '--porcelain', '--', 'src', 'web', 'Cargo.toml', 'Cargo.lock');
  if (same) console.log('(两版是同一份代码: 只能看出跑不跑得通。要和更早的比, 加 --old=提交)');
  console.log(kit.lab('make', program, place('lab'), flags.stay ? 0 : HOLD));

  if (flags.stay) {
    const boards = await Promise.all([open('old', older), open('new', program, flags.new ? [] : ['--web-dir', path.join(ROOT, 'web')])]);
    console.log(`\n旧版 http://127.0.0.1:${boards[0].port}/\n新版 http://127.0.0.1:${boards[1].port}/${flags.new ? '' : '   (页面直接从 web/ 读, 改完刷新就行)'}\n数据都是编的, 每 5 分钟照常结算。按 Ctrl+C 关掉。`);
    for (;;) { kit.tick(boards.map((board) => board.folder)); await kit.wait(5000); }
  }

  if (['api', 'all', 'pages', 'settling', 'restart'].some(wanted)) {
    const pair = GROUPS.slice(0, 4).some(wanted) ? await Promise.all([open('old', older), open('new', program)]) : [], ports = pair.map((board) => board.port);
    if (wanted('api')) await script('api', 'api.js', ...ports);
    if (wanted('all')) await Promise.all(['pc', 'phone'].map((kind) => script('all_' + kind, 'all.js', kind, ...ports)));
    if (wanted('pages')) await Promise.all(['pc', 'phone'].map((kind) => script('pages_' + kind, 'pages.js', kind, ...ports)));
    // 这两组要往缓存里放新的轮次, 放在只看不改的后面
    await Promise.all([
      wanted('settling') && script('settling', 'settling.js', ...ports, BATCHES, ...pair.map((board) => board.folder)),
      wanted('restart') && script('restart', 'restart.js', program, older, copy('restart'))
    ]);
    await Promise.all(pair.map((board) => board.stop()));
  }
  if (wanted('edge')) await Promise.all(['pc', 'phone'].map(async (kind) => {
    const board = await open('edge_' + kind, program);
    await script('edge_' + kind, 'edge.js', kind, board.port, at('shots'), board.folder);
    await board.stop();
  }));
  if (wanted('layout')) {
    // "实时监控""对手方"要连着接口才有内容: 另开一个连着假接口的, 缓存从空的开始拉
    const api = await fake.start(0, HISTORY), folder = place('online');
    fs.mkdirSync(folder, { recursive: true });
    fs.writeFileSync(path.join(folder, 'watchlist.json'), JSON.stringify({ [fake.people.hero]: { note: '', added: 1 } }));
    const boards = await Promise.all([open('layout', program), kit.board(program, folder, await kit.freePort(), ['--watchlist', path.join(folder, 'watchlist.json')], api.port)]);
    await Promise.all(['pc', 'phone'].map((kind) => script('layout_' + kind, 'layout.js', kind, ...boards.map((board) => board.port), at('shots'))));
    await Promise.all(boards.map((board) => board.stop()));
    await api.stop();
  }

  const bad = results.filter((one) => !one.ok).map((one) => one.label);
  console.log(`\n${bad.length ? '没过的: ' + bad.join('、') : '全部通过'}; 用了 ${Math.round((Date.now() - began) / 1000)} 秒。每一项的记录在 ${at('logs')}${wanted('edge') || wanted('layout') ? ', 截图在 ' + at('shots') : ''}`);
  process.exit(bad.length || !results.length ? 1 : 0);
});
