.PHONY: all install types pdf-deps frontend front-build build docker-build-binary docker-build-runtime dev-binary dev make-dev check test tests test-e2e test-granular doc doc-open docs clean

.DEFAULT_GOAL := all

CARGO ?= cargo
BUN ?= bun
BUNX ?= bunx

install:
	$(BUN) install
	cd frontend && $(BUN) install

# Default: generate types, ensure deps, fetch PDF assets, build frontend, then build the server binary
all: install types pdf-deps frontend build


# Copy pdf.js worker/main artifacts from node_modules into frontend/public so
# the Vite build will include them and the compiled Rust binary will embed them.
pdf-deps:
	@echo "Ensuring pdf.js files are available in frontend/public/vendor/pdfjs"
	@mkdir -p frontend/public/vendor/pdfjs
	@if [ -d frontend/node_modules/pdfjs-dist/build ]; then \
		cp -a frontend/node_modules/pdfjs-dist/build/* frontend/public/vendor/pdfjs/ 2>/dev/null || true; \
	else \
		echo "pdfjs-dist not installed in frontend; running frontend install"; \
		cd frontend && $(BUN) install && cp -a node_modules/pdfjs-dist/build/* public/vendor/pdfjs/ 2>/dev/null || true; \
	fi

types:
	$(CARGO) run -p xtask -- generate-types

frontend:
	cd frontend && rm -rf dist && $(BUN) run build

front-build: frontend

build: frontend
	$(CARGO) build --release

docker-build-binary:
	docker build -f Dockerfile.build --target artifact -t easytex-builder .

docker-build-runtime: build
	docker build -f Dockerfile -t easytex-runtime .

dev-binary: frontend
	$(CARGO) run -- serve example

dev:
	$(BUNX) concurrently -k -p "[{name}]" -n "Rust,Types,Vite" -c "cyan,magenta,yellow" \
		"$(CARGO) watch -w src -x 'run -- serve example'" \
		"$(CARGO) watch -w src -x 'run -p xtask -- generate-types'" \
		"cd frontend && $(BUN) run dev"

make-dev: dev

check: frontend
	$(CARGO) fmt --check
	$(CARGO) clippy --all-targets -- -D warnings
	$(CARGO) test

test:
	$(CARGO) test

tests: check test-e2e

test-e2e:
	$(BUN) run test

test-granular:
	$(BUNX) playwright test tests/granular.spec.ts

doc:
	$(CARGO) doc --no-deps --workspace --document-private-items

doc-open:
	$(CARGO) doc --no-deps --workspace --document-private-items --open

docs: doc-open

clean:
	$(CARGO) clean
	rm -rf frontend/dist
	rm -rf target/
