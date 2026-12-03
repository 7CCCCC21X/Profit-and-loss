# 网页看板的容器镜像。只用 Python 标准库, 没有要安装的依赖。
# Railway 这类平台会自动用这个文件构建, 启动命令留空即可; 用法见 README 的"部署到服务器"。
FROM python:3.12-slim

WORKDIR /app
COPY predict_pnl.py predict_rank.py predict_web.py ./
COPY web ./web

# 缓存和观察列表都放在 /data: 把持久化的盘挂到这里, 重新部署后数据还在
ENV PREDICT_CACHE_DIR=/data/cache \
    PYTHONDONTWRITEBYTECODE=1 \
    PYTHONUNBUFFERED=1

# docker stop 时像按 Ctrl+C 一样正常退出
STOPSIGNAL SIGINT

# 端口用平台给的 PORT, 没有就是 8787。API Key、访问密码从环境变量来, 不要写进镜像
CMD ["/bin/sh", "-c", "exec python3 predict_web.py --host 0.0.0.0 --port \"${PORT:-8787}\" --watchlist /data/watchlist.json"]
