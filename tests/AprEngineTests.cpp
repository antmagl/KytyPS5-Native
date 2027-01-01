// The APR command engine (libAmpr.cpp) on plain host files: every read lands, completion writes come after the reads
// before them, and look-ahead (KYTY_APR_LOOKAHEAD, 3 here unless set) keeps overlapping reads ordered.
#include "libs/libAmpr.cpp"

#include <gtest/gtest.h>

#include <random>

namespace Libs::LibAmpr::Ampr {
namespace {

using State = CommandBufferState;

constexpr uint64_t kFileSize = 64ull << 20;

uint64_t Word(uint32_t file, uint64_t index) {
	return (index + 1) * 0x9E3779B97F4A7C15ull ^ (static_cast<uint64_t>(file) << 56);
}

class AprEngine: public testing::Test {
protected:
	static void SetUpTestSuite() {
		s_dir = std::filesystem::temp_directory_path() / ("kyty_apr_engine_" + std::to_string(::getpid()));
		std::filesystem::create_directories(s_dir);
		for (uint32_t f = 1; f <= 3; f++) {
			std::vector<uint64_t> words(kFileSize / 8);
			for (size_t i = 0; i < words.size(); i++) {
				words[i] = Word(f, i);
			}
			const auto path = s_dir / std::to_string(f);
			FILE*      out  = std::fopen(path.c_str(), "wb");
			ASSERT_NE(out, nullptr);
			ASSERT_EQ(std::fwrite(words.data(), 8, words.size(), out), words.size());
			std::fclose(out);
			AprShared::g_files.push_back({path, kFileSize, false});
		}
	}
	static void TearDownTestSuite() { std::filesystem::remove_all(s_dir); }

	static void Add(Submission& s, State::CommandData data) { s.commands.push_back({s.commands.size() * 16, std::move(data)}); }
	static void Submit(CommandEngine& engine, Submission s) {
		s.seq = g_queue_order.Register(false, s.commands);
		engine.Submit(0, std::move(s));
	}
	static uint64_t Load(uint64_t& value) { return std::atomic_ref(value).load(std::memory_order_acquire); }
	static bool     Until(uint64_t& value, uint64_t expected, int ms = 20000) {
		for (const auto end = std::chrono::steady_clock::now() + std::chrono::milliseconds(ms); std::chrono::steady_clock::now() < end;) {
			if (Load(value) == expected) {
				return true;
			}
			std::this_thread::yield();
		}
		return false;
	}
	static uint64_t Address(const void* p) { return reinterpret_cast<uint64_t>(p); }

	inline static std::filesystem::path s_dir;
};

TEST_F(AprEngine, StreamDeliversEveryReadBeforeItsLabel) {
	struct Target {
		uint32_t              file;
		uint64_t              offset;
		std::vector<uint64_t> data;
	};
	constexpr size_t                 kSubmissions = 300;
	std::vector<std::vector<Target>> targets(kSubmissions);
	std::vector<uint64_t>            labels(kSubmissions);
	std::mt19937_64                  random(7);
	g_counters[1] = 0;
	g_counters[2] = 0;
	for (auto& reads: targets) {
		for (size_t n = 1 + random() % 50; reads.size() < n;) {
			uint64_t   offset = random() % (kFileSize / 2) & ~4095ull;
			const auto file   = static_cast<uint32_t>(1 + random() % 3);
			for (int run = 0; run < 3; run++) {
				const uint64_t size = 4096 * (1 + random() % (run == 0 ? 80 : 8));
				reads.push_back({file, offset, std::vector<uint64_t>(size / 8)});
				offset += size;
			}
		}
	}
	CommandEngine engine(Engine::Apr, 7, 6);
	std::jthread  title([&] {
        for (size_t i = 0; i < kSubmissions; i++) {
            Submission s;
            Add(s, State::WaitCommand {1, i / 2, 4, true}); // the title's own counter, some of them late
            Add(s, State::WaitCommand {2, i > 8 ? i - 8 : 0, 4, true}); // written by an earlier submission
            for (auto& t: targets[i]) {
                Add(s, State::ReadFileCommand {t.file, Address(t.data.data()), t.data.size() * 8, t.offset});
            }
            Add(s, State::WriteCounterCommand {2, static_cast<uint32_t>(i + 1)});
            Add(s, State::WriteAddressCommand {Address(&labels[i]), i + 1});
            Submit(engine, std::move(s));
            if (i % 3 == 0) {
                std::this_thread::sleep_for(std::chrono::microseconds(100));
            }
            g_counters[1].store(static_cast<uint32_t>(i), std::memory_order_release);
        }
    });
	for (size_t i = 0; i < kSubmissions; i++) {
		ASSERT_TRUE(Until(labels[i], i + 1)) << "submission " << i;
		for (const auto& t: targets[i]) {
			for (size_t w = 0; w < t.data.size(); w++) {
				ASSERT_EQ(t.data[w], Word(t.file, t.offset / 8 + w)) << "submission " << i;
			}
		}
	}
}

TEST_F(AprEngine, OverlappingReadsLandInOrder) {
	CommandEngine         engine(Engine::Apr, 7, 6);
	std::vector<uint64_t> data((1u << 20) / 8);
	for (uint64_t round = 1; round <= 50; round++) {
		uint64_t   done = 0;
		Submission a, b;
		Add(a, State::ReadFileCommand {1, Address(data.data()), 1u << 20, 0});
		Add(b, State::ReadFileCommand {2, Address(data.data() + 512), 4096, 0});
		Add(b, State::WriteAddressCommand {Address(&done), 1});
		Submit(engine, std::move(a));
		Submit(engine, std::move(b));
		ASSERT_TRUE(Until(done, 1));
		ASSERT_EQ(data[512], Word(2, 0));
		ASSERT_EQ(data[0], Word(1, 0));
		ASSERT_EQ(data[1024], Word(1, 1024));
	}
}

} // namespace
} // namespace Libs::LibAmpr::Ampr

int main(int argc, char** argv) {
	::setenv("KYTY_APR_LOOKAHEAD", "3", 0);
	testing::InitGoogleTest(&argc, argv);
	return RUN_ALL_TESTS();
}
