FROM node:24-slim

RUN apt-get update && apt-get install -y --no-install-recommends git curl ca-certificates \
  && rm -rf /var/lib/apt/lists/*

WORKDIR /app/worker

COPY package.json ./
RUN npm install --omit=dev --no-audit --no-fund

COPY *.mjs *.ts LICENSE ./

ENV HVN_DATA_DIR=/data \
    ENGINE_POOL_DIR=/engine-pool \
    WORKER_HIGH_PRIORITY=true

VOLUME ["/data", "/engine-pool"]

ENTRYPOINT ["node", "tether.mjs"]
