FROM rust:1.100-bookworm
WORKDIR /work
COPY Cargo.toml Cargo.lock build.rs ./
COPY src/bin/fishaudio.rs src/bin/fishaudio.rs
RUN cargo fetch --locked

COPY LICENSE THIRD_PARTY_NOTICES.txt README.md ./
COPY src/ src/
COPY data/ data/
COPY tests/ tests/
COPY scripts/ scripts/
RUN --network=none python3 -c 'import socket; assert {name for _, name in socket.if_nameindex()} == {"lo"}, "Regression tests require loopback-only networking"' \
    && cargo test --offline --locked \
    && python3 -m unittest discover -s tests -p 'test_*.py'
