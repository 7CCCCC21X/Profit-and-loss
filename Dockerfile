# 网页看板的容器镜像, 分两步构建:
#   1. 编译 predict-book(Rust 写的, 负责录订单簿和策略分析);
#   2. 看板本身只用 Python 标准库, 没有要安装的依赖 —— 把编译好的 predict-book 放到脚本旁边就行。
# Railway 这类平台会自动用这个文件构建, 启动命令留空即可; 用法见 README 的"部署到服务器"。

# 两步用同一个 Debian 版本(bookworm), 这样编译出来的程序在第二步的镜像里一定能运行
FROM rust:1-slim-bookworm AS book

WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src ./src
# 页面文件会被打进程序里(predict web 用), 编译时要在
COPY web ./web
RUN cargo build --release --locked


FROM python:3.12-slim-bookworm

WORKDIR /app
COPY predict_pnl.py predict_rank.py predict_web.py ./
COPY web ./web
# 程序现在叫 predict(正在把整个工具迁到 Rust); 用旧名字 predict-book 启动时行为不变
COPY --from=book /build/target/release/predict ./predict-book

# 缓存、录下来的订单簿和观察列表都放在 /data: 把持久化的盘挂到这里, 重新部署后数据还在
ENV PREDICT_CACHE_DIR=/data/cache \
    PYTHONDONTWRITEBYTECODE=1 \
    PYTHONUNBUFFERED=1

# docker stop 时像按 Ctrl+C 一样正常退出(看板会顺带让后台的录制程序收尾)
STOPSIGNAL SIGINT

# 端口用平台给的 PORT, 没有就是 8787。API Key、访问密码从环境变量来, 不要写进镜像。
# 要在后台录订单簿, 再加一个环境变量 PREDICT_RECORD=1(见 README"订单簿录制与策略分析")
CMD ["/bin/sh", "-c", "exec python3 predict_web.py --host 0.0.0.0 --port \"${PORT:-8787}\" --watchlist /data/watchlist.json"]
