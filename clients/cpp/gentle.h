// SPDX-License-Identifier: MIT
// Finds the speed at which the packets of others on the same line do not have to wait.
//
// A download that takes all it can fills the queue in front of the line's narrowest part, and a game's packets wait in
// the same queue. The time a small message takes there and back shows how full it is: the shortest time of the last
// minutes is the empty line, everything above is waiting. Below 25 ms of it the speed grows, above it shrinks.
#pragma once
#include <algorithm>
#include <array>
#include <chrono>
#include <deque>
#include <optional>

namespace warriorspy::content {

using Clock = std::chrono::steady_clock;
inline double seconds(Clock::duration time) { return std::chrono::duration<double>(time).count(); }

/// How long messages wait on the way, in seconds.
class Delay {
public:
    void sample(double time, Clock::time_point now) {
        if (minutes.empty() || seconds(now - minutes.back().since) > 30) minutes.push_back({now, time});
        minutes.back().least = std::min(minutes.back().least, time);
        while (minutes.size() > 6) minutes.pop_front();
        least = std::min(least.value_or(time), time);
    }
    /// The least waiting since the last call. `open` is the age of the oldest message that is not back yet: a lost packet
    /// holds all of them up for a moment and says nothing about the queue, so only a long time counts.
    std::optional<double> take(double open) {
        if (minutes.empty()) return {};
        double base = minutes.front().least;
        for (const auto& minute : minutes) base = std::min(base, minute.least);
        auto now = least;
        if (!now && open > base + 0.3) now = open;
        least.reset();
        if (!now) return {};
        return *now - base;
    }

private:
    struct Part {
        Clock::time_point since;
        double least;
    };
    std::deque<Part> minutes;
    std::optional<double> least;
};

/// The speed of one direction, in bytes a second.
///
/// When messages wait too long, the line is full, and what goes through is all that it carries: the speed becomes that,
/// less a part that lets the queue shrink in a third of a second. When hardly any wait, the speed grows. In between it
/// stays: some milliseconds are only the clocks of busy machines.
class Gentle {
public:
    static constexpr double target = 0.025, shrink = 0.3, slowest = 48 * 1024, fastest = 1e9;
    double rate() const { return speed; }
    /// Every tenth of a second. `used`: the bytes a second that really went through since the last call.
    void update(double delay, double used) {
        // The most of the last second: a lost packet stops everything for a moment and says nothing about the line.
        recent[at++ % recent.size()] = through = (used + through) / 2;
        const double carries = *std::max_element(recent.begin(), recent.end());
        if (delay > target) {
            speed = std::min(speed, carries * std::clamp(1 + (target / 2 - delay) / shrink, 0.5, 1.0));
            starting = false;
        } else if (delay < target / 2 && used > 0.6 * speed) {
            // Else something else holds it back, and nothing was learned.
            speed *= starting ? 1.15 : 1.02;
        }
        speed = std::clamp(speed, slowest, fastest);
    }

private:
    double speed = 64 * 1024, through = 0;
    std::array<double, 10> recent{};
    size_t at = 0;
    bool starting = true;
};

}  // namespace warriorspy::content
