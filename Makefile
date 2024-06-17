TEST = test_parser
TEST = test_lexer
TEST = test_execute
TEST = test_expectb
TEST =
TEST = test_send

all:
	cargo run -- abc.bexpect socket

test:
	cargo test $(TEST) -- --nocapture --test-threads=1

.PHONY: doc
doc:
	cd doc && make

.PHONY: clean
clean:	doc-clean
	cargo clean

.PHONY: doc-clean
doc-clean:
	cd doc && make clean
