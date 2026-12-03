# 网页看板的容器镜像, 分两步构建:
#   1. 编译 predict(Rust 写的; 页面文件也打在这个程序里);
#   2. 运行用的镜像里只放这一个程序, 不需要别的依赖。
# Railway 这类平台会自动用这个文件构建, 启动命令留空即可; 用法见 README 的"部署到服务器"。

# 两步用同一个 Debian 版本(bookworm), 这样编译出来的程序在第二步的镜像里一定能运行
FROM rust:1-slim-bookworm AS build

WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src ./src
# 页面文件会被打进程序里, 编译时要在
COPY web ./web
RUN cargo build --release --locked


FROM debian:bookworm-slim

COPY --from=build /build/target/release/predict /usr/local/bin/predict

WORKDIR /app

# 缓存、录下来的订单簿和观察列表都放在 /data: 把持久化的盘挂到这里, 重新部署后数据还在
ENV PREDICT_CACHE_DIR=/data/cache

# docker stop 时像按 Ctrl+C 一样正常退出(看板会顺带让后台的录制收尾)
STOPSIGNAL SIGINT

# 端口用平台给的 PORT, 没有就是 8787。API Key、访问密码从环境变量来, 不要写进镜像。
# 要在后台录订单簿, 再加一个环境变量 PREDICT_RECORD=1(见 README"订单簿录制与策略分析")
CMD ["/bin/sh", "-c", "exec predict web --host 0.0.0.0 --port \"${PORT:-8787}\" --watchlist /data/watchlist.json"]
