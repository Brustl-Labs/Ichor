.PHONY: help build lint test bootstrap fuzz-smoke sanitize fuzz-nightly

# Toolchain-agnostic verification entry points for Brustl-Labs/Ichor.
# CI workflows (.github/workflows/ci.yml and .github/workflows/nightly-qa.yml)
# invoke the same underlying scripts/verify.sh targets.

FUZZ_TARGET ?= fuzz_lexer
FUZZ_BACKEND ?= libfuzzer
FUZZ_DURATION ?= 300
SANITIZE_MODE ?= asan+ubsan

help:
	@./scripts/verify.sh help

build:
	@./scripts/verify.sh build

lint:
	@./scripts/verify.sh lint

test:
	@./scripts/verify.sh test

bootstrap:
	@./scripts/bootstrap.sh

fuzz-smoke:
	@./scripts/verify.sh fuzz-smoke

sanitize:
	@./scripts/verify.sh sanitize --mode=$(SANITIZE_MODE)

fuzz-nightly:
	@./scripts/verify.sh fuzz-nightly --backend=$(FUZZ_BACKEND) --target=$(FUZZ_TARGET) --duration=$(FUZZ_DURATION)
