set dotenv-load

dev:
    cd web && npm run dev &
    cargo run -p korafs-server -- --config config.example.yaml

build-web:
    cd web && npm install && npm run build

build: build-web
    cargo build --release -p korafs-server

check:
    cargo check --workspace

docker:
    docker build -f deploy/Dockerfile -t korafs:latest .
