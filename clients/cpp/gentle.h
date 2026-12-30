// SPDX-License-Identifier: MIT
// Finds the speed at which the packets of others on the same line do not have to wait.
//
// A download that takes all it can fills the queue in front of the line's narrowest part, and a game's packets wait in
// the same queue. The time a small message takes there and back shows it. But on a real line that time changes by tens
// of ms without any load, and others fill the queue, too. So a long time alone means little: the speed is lowered for a
// moment. When the time falls, the queue was ours, else that is how the line is now, and the speed goes back up.
#pragma once
#include <algorithm>
#include <array>
#include <chrono>
#include <cmath>
#include <optional>

namespace warriorspy::content {

using Clock = std::chrono::steady_clock;
inline double seconds(Clock::duration time) { return std::chrono::duration<double>(time).count(); }

/// How long messages are on the way, there and back, in seconds.
class Delay {
public:
    void sample(double time) {
        least = std::min(least.value_or(time), time);
        base = std::min(base.value_or(time), time);
    }
    /// The least time since the last call. `open` is the age of the oldest message that is not back yet: a lost packet
    /// holds all of them up for a moment and says nothing about the queue, so only a long time counts.
    std::optional<double> take(double open) {
        auto now = least;
        if (!now && base && open > *base + 0.3) now = open;
        least.reset();
        return now;
    }
    /// The least time ever on this line, 0 if there is none yet.
    double shortest() const { return base.value_or(0); }

private:
    std::optional<double> least, base;
};

/// The speed of one direction, in bytes a second.
///
/// It grows, first fast, and stops when messages wait longer than usual on this line. Then it is lowered (`testing`).
/// Either the wait gets shorter: the line was full, and the speed grows on slowly. Or it does not: this wait is usual now,
/// and the speed goes back to what it was.
class Gentle {
public:
    static constexpr double target = 0.025, shrink = 0.3, slowest = 48 * 1024, fastest = 1e9;
    Gentle() = default;
    /// For a line that may already be full: `shortest` is the least delay it ever had. The queue is seen at once then.
    explicit Gentle(double shortest) : usual(shortest) {}
    double rate() const { return speed; }
    /// About every tenth of a second. `delay`: of a message now. `used`: the bytes a second that really went through
    /// since the last call.
    void update(double delay, double used) {
        // The least of the last moments: most of what a line does by itself is short. A queue is not.
        if (at) jumps += (std::abs(delay - last) - jumps) * 0.05;
        last = delay;
        delays[at % delays.size()] = delay;
        const double now = *std::min_element(delays.begin(), delays.begin() + std::ptrdiff_t(std::min(at + 1, delays.size())));
        // The most of the last second: a lost packet stops everything for a moment and says nothing about the line.
        through = (used + through) / 2;
        carried[at % carried.size()] = through;
        const double carries = *std::max_element(carried.begin(), carried.end());
        usual = usual > 0 ? usual + (now - usual) * (now < usual ? 0.1 : 0.02) : now;
        ++at;
        if (carries <= 0) return;  // nothing is on the way yet
        const double waits = now - usual;
        // On a line that is even by itself, a short wait says as much.
        allowed = std::min(target, 0.01 + jumps);
        ++since;
        // When the speed grows fast, the queue must be seen before it is certain.
        uneven += (delay - now - uneven) * 0.1;
        const bool fast = step > 0.04, rises = delay - usual > allowed / 2 + 2 * uneven;
        if (testing) {
            // What the lower speed did shows after one way there and back. Until then the queue may still have grown.
            const auto lag = 3 + size_t(usual * 10);
            if (since <= lag) lower(now, carries);
            if (since <= lag + 2) before = std::max(before, now);
            if (waits < allowed / 2 && !rises) {
                testing = false;
                if (since < 3) {
                    speed = std::max(speed, was);  // that was no queue, none goes away so fast
                } else {
                    if (fast) speed = std::max(speed, std::min(was, carries));
                    // At once to what surely fits, or the queues of others that come and go push it down for good.
                    speed = std::max(speed, 0.85 * std::min(was, top));
                    full(top);
                }
            } else if (since > lag + 5) {
                if (before - now < std::min((before - usual) / 2, 0.02)) {
                    testing = false;
                    usual = now;
                    speed = std::max(speed, std::min(was, carries));
                    step *= 1.5;
                } else {
                    full(top);
                    test(now, carries);
                }
            }
        } else if (waits > allowed || (fast && rises)) {
            test(now, carries);
        } else if (used > 0.6 * speed) {
            // Else something else holds it back, and nothing is learned. Never far above what the line has carried, or the
            // queue is long before it is seen. A slow one grows by a larger part, or it stays the slow one beside others.
            const double room = std::clamp(2 - 2 * waits / allowed, 0.0, 1.0);
            const double least = std::min(8000 / speed, 0.04);
            const double grow = std::max(speed < 0.9 * wall ? std::max(step, 0.05) : step, least);
            const double most = carries * (1 + (fast ? 3 : 2) * grow);
            speed = std::max(speed, std::min(most, speed * (1 + grow * room)));
            // Well above the speed at which the line was full the last time: it was not, or there is more room now.
            step *= 1 + (speed > 1.15 * wall ? 0.15 : 0.02) * room;
        }
        step = std::clamp(step, 0.02, 0.15);
        speed = std::clamp(speed, slowest, fastest);
    }

private:
    void test(double now, double carries) {
        testing = true;
        since = 0;
        was = speed;
        top = carries;
        before = now;
        lower(now, carries);
    }

    /// The line was full, it seems. When that comes at a higher speed each time, it is the queue of others that comes and goes.
    void full(double carries) {
        step *= wall > 0 && carries > 1.1 * wall ? 1.5 : 0.33;
        wall = carries;
    }

    /// What goes through is all that the line carries: a part less lets the queue shrink in a third of a second.
    void lower(double now, double carries) {
        if (now - usual > allowed) {
            // Now the line is full, and what goes through on average is what it has, not the most of a second.
            carries = 0;
            for (size_t i = 1; i <= 6; ++i) carries += carried[(at + carried.size() - i) % carried.size()] / 6;
        }
        const double part = 1 + (target / 2 - (now - usual)) / shrink;
        speed = std::min(speed, std::clamp(carries, 0.6 * was, was) * std::clamp(part, 0.5, step > 0.04 ? 0.95 : 0.85));
    }

    double speed = 128 * 1024, through = 0;
    double usual = 0;                     // the delay of the line without a queue of ours
    double last = 0, jumps = 0.02;        // the delay before, and how much it changes from one to the next
    double uneven = 0, allowed = target;  // how far single delays are above the least; how long messages may wait
    double before = 0, was = 0, top = 0;  // the delay, the speed and what the line carried before it was lowered
    double wall = 0;                      // what the line carried when it was full
    double step = 0.15;                   // how much faster every tenth of a second
    std::array<double, 10> carried{};
    std::array<double, 3> delays{};
    size_t at = 0, since = 0;  // calls, and calls since the last test began
    bool testing = false;
};

}  // namespace warriorspy::content
