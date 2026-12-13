# Stage 1: Build the statically linked Rust binary
FROM rust:bookworm AS builder

WORKDIR /app
ENV CARGO_BUILD_JOBS=2

# Cache dependencies first
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src && echo "fn main() {}" > src/main.rs
RUN cargo build --release && rm -rf src

# Build the application
COPY src ./src
COPY templates ./templates
COPY static ./static
RUN touch src/main.rs && cargo build --release

# Stage 2: Minimal runtime image with OCR and document conversion tools
FROM debian:bookworm-slim AS runtime

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    curl \
    tesseract-ocr \
    tesseract-ocr-eng \
    poppler-utils \
    qpdf \
    ghostscript \
    zbar-tools \
    libheif-examples \
    imagemagick \
    && rm -rf /var/lib/apt/lists/*

RUN useradd --create-home --shell /bin/sh dokeep
WORKDIR /app

COPY --from=builder /app/target/release/dokeep /usr/local/bin/dokeep
COPY static ./static

RUN mkdir -p /data /consume && chown -R dokeep:dokeep /data /consume /app
USER dokeep

ENV DOKEEP_BIND_ADDR=0.0.0.0:8080 \
    DOKEEP_DATA_DIR=/data \
    DOKEEP_CONSUME_DIR=/consume \
    DOKEEP_AI_ENABLED=true \
    DOKEEP_OCR_LANG=eng

EXPOSE 8080

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD curl -fsS http://127.0.0.1:8080/health || exit 1

ENTRYPOINT ["/usr/local/bin/dokeep"]
