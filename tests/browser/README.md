# 浏览器检查

改完看板以后, 用真的浏览器把新版点一遍, 和旧版逐页、逐步地比: 哪一步、哪一行字不一样, 都会列出来。

- **不碰真数据**: 数据全是编的(29 个市场、一万六千多个地址、最近 8 天), 不联网, 也没有一个真地址;
  检查用的看板开着离线模式, 环境变量里的 API Key、Telegram 设置都不会带进去。
- **不影响部署**: 这个目录不会编进程序, 也不进 Docker 镜像。跑的时候产生的东西都在 `target/browser/` 里(不进 git), 看板跑完就关、缓存跑完就删。

## 怎么跑

要装: Rust、Node.js 18 以上、Python 3 和 numpy(`pip install numpy`)、Playwright 和它的 Chromium
(`npm install -g playwright && npx playwright install chromium`)。Linux、macOS 都行。

```bash
node tests/browser/run.js                   # 现在的代码, 和已经推送的那一版比, 全部跑一遍
node tests/browser/run.js --old=2d0b799     # 和指定的提交比(也可以给编译好的程序的路径)
node tests/browser/run.js api all           # 只跑这几组
node tests/browser/run.js --only=搜索 all    # 只做名字对得上的(正则; api、all、pages、edge 认)
node tests/browser/run.js --stay            # 不检查, 只把旧版、新版两个看板开着, 自己去点; 按 Ctrl+C 关掉
```

头一次要编译两个版本, 旧版编过一次就留着下次用。全部通过时退出码是 0, 有没过的是 1。
屏幕上只写没过的; 每一项的记录在 `target/browser/logs/`, 边角情况的截图在 `target/browser/shots/`。

## 查什么

| 组 | 文件 | 内容 |
| :-- | :-- | :-- |
| `api` | `api.js` | 31 个接口: 同一个问题, 新版的回答和旧版逐字节一样。多出来的字段可以(会写出来), 旧版有的一个数都不能变(只有异常监控那个接口里, 看板自己的时间和报警记录不比) |
| `all` | `all.js` | "全部市场"页: 排序、翻页、搜索、筛选、换范围、看一个地址、导出, 每一步整页的字和 CSV 都和旧版比 |
| `pages` | `pages.js` | 别的页面(排行榜、地址、观察列表、轮次复盘、对手方、策略、钱包研究)各打开一遍比, 新版不能有报错 |
| `settling` | `settling.js` | "全部市场"页开着不动, 连着结算 8 批: 自己换上新的、和旧版一样, 而且每次只下载变了的那一点 |
| `restart` | `restart.js` | 页面开着, 看板重启、退回旧版、再换成新版: 页面自己跟上, 和重新打开的一样 |
| `edge` | `edge.js` | "全部市场"页的边角: 网慢、没取到、等的时候又有别的事、导出、看板还在整理、正在打字时结算(只看新版) |

`all`、`pages`、`edge` 电脑和模拟手机各跑一遍, `settling` 两种一起开着。

## 看结果

- **有意改了页面的字或者数**: 那几处会列成没过。看一眼列出来的是不是只有想改的, 别的一处都不该有。
- **偶尔有一项没过**: 近 24 小时的窗口每 5 分钟往前挪一格, 脚本会避开那一下; 机器太忙、跑得太慢时还是可能碰上。
  先单独重跑那一组, 还是没过才是真的。

## 加新的检查

- 多点一步: 在 `all.js` 的 `steps` 里加一行 `[名字, 动作]`; 别的页面在 `pages.js` 里加一行 `visit(名字, 网址)`, 接口在 `api.js` 的 `urls` 里加一行。
- 写的时候不用每次从头来: 一边 `run.js --stay` 开着(新版的页面直接从 `web/` 读, 改完刷新就行),
  一边单独跑 `node tests/browser/all.js pc <旧版端口> <新版端口> --only=正则`。
- 共用的(开看板、开页面、数下载了多少、等页面静下来)在 `kit.js`, 编数据在 `lab.py`。
- "实时监控"、"对手方"要连着接口才有内容: `fake.js` 是一个只开在本机的假接口(轮次、地址、成交、盘口都是编的, 按真的时间结算),
  `node tests/browser/fake.js 端口` 开着, 看板换一个空的 `--cache-dir`, 加 `--base-url http://127.0.0.1:端口` 指过去就行, 不用 API Key。
