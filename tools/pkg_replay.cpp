// pkg_replay <package> <trace> [threads] [max requests]: reads what a game read (KYTY_PKG_REQUEST_TRACE), as fast as
// possible and in the recorded order, so cache and decoder settings can be compared without the game.
//   KYTY_PKG_CACHE_MB=1024 KYTY_PKG_STATS=1 pkg_replay game.pkg trace.bin
#include "common/pkgArchive.h"

#include <atomic>
#include <chrono>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <ctime>
#include <thread>
#include <vector>

int main(int argc, char** argv) {
	struct Record {
		uint64_t offset;
		uint32_t size, id, ms, zero;
	};
	if (argc < 3) {
		std::fprintf(stderr, "usage: pkg_replay <package> <trace> [threads] [max requests]\n");
		return 1;
	}
	const auto package = Common::PkgArchive::Open(argv[1]);
	std::FILE* in      = std::fopen(argv[2], "rb");
	if (!package || in == nullptr) {
		std::fprintf(stderr, "pkg_replay: cannot open the package or the trace\n");
		return 1;
	}
	const size_t        limit = argc > 4 ? std::strtoull(argv[4], nullptr, 0) : SIZE_MAX;
	std::vector<Record> records;
	for (Record r {}; records.size() < limit && std::fread(&r, sizeof(r), 1, in) == 1;) {
		records.push_back(r);
	}
	std::fclose(in);
	std::atomic<size_t>   next {0};
	std::atomic<uint64_t> bytes {0};
	const auto            start = std::chrono::steady_clock::now();
	const auto            cpu   = std::clock();
	std::vector<std::thread> threads;
	for (int t = argc > 3 ? std::atoi(argv[3]) : 6; t > 0; t--) {
		threads.emplace_back([&] {
			std::vector<uint8_t> data;
			for (size_t i = next++; i < records.size(); i = next++) {
				const auto& r = records[i];
				data.resize(r.size);
				bytes += package->Read(r.id, r.offset, r.size, data.data());
			}
		});
	}
	for (auto& t: threads) {
		t.join();
	}
	const double wall = std::chrono::duration<double>(std::chrono::steady_clock::now() - start).count();
	std::printf("requests=%zu bytes=%.2fGB wall=%.2fs cpu=%.2fs %.0fMB/s\n", records.size(), static_cast<double>(bytes) / 1e9, wall,
	            static_cast<double>(std::clock() - cpu) / CLOCKS_PER_SEC, static_cast<double>(bytes) / wall / 1e6);
	std::fflush(stdout);
	std::quick_exit(0); // runs the reader's KYTY_PKG_STATS exit line
}
