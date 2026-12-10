.PHONY: test test-plugins test-knowledge test-learning

# Focused edit loops; `make test` and CI retain the full package gate.
test:
	npm --prefix webui test
	cargo test --locked -p bilistream

test-plugins:
	python3 -m unittest discover -s plugin-packs/bluedafeiyu-characters -p 'test_*.py'
	npm --prefix webui run test:plugins
	cargo test --locked -p bilistream --lib -- \
		notify::assistant_plugins:: \
		notify::stickers::plugin:: \
		webui::api::notify_plugins:: \
		webui::api::notify_shared::transport_tests::plugin_tests:: \
		notify::worker::tests::llm::image_generation::plugin_tests::

test-knowledge:
	npm --prefix webui run test:knowledge
	cargo test --locked -p bilistream --lib -- \
		notify::llm::knowledge:: \
		notify::llm::packs:: \
		notify::llm::meme::

test-learning:
	npm --prefix webui run test:learning
	cargo test --locked -p bilistream --lib -- \
		notify::llm::learner:: \
		notify::llm::learned:: \
		webui::api::notify_learned \
		webui::api::notify_learning_runs
