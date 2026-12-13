#!/bin/sh
# Deep sleep (core power-down) test on the Tab A, run as root. RAM only:
# nothing is written to storage, a restart undoes every step.
#
#   run-test.sh read      the PMU CPU registers, as they are
#   run-test.sh prep      set the vendor CPU options (cheip-cpupmu apply=1)
#   run-test.sh on CPUS   turn the core power-down state on for these CPUs
#                         (e.g. "3", then "1 2 3", then "1 2 3 4 5 6 7")
#   run-test.sh load SECS keep every core busy for SECS seconds, in bursts,
#                         so cores go in and out of the state many times
#   run-test.sh show      usage of each state per CPU
#   run-test.sh off       the state off again on every CPU
set -u
D=$(dirname "$0")
state_of() { # the cpuidle state named cpu-sleep for CPU $1
	for s in /sys/devices/system/cpu/cpu$1/cpuidle/state*; do
		[ "$(cat "$s/name")" = cpu-sleep ] && { echo "$s"; return; }
	done
}
case "${1:-}" in
	read) rmmod cheip-cpupmu 2>/dev/null; insmod "$D/cheip-cpupmu.ko" && dmesg | grep cheip-cpupmu | tail -8 ;;
	prep) rmmod cheip-cpupmu 2>/dev/null; insmod "$D/cheip-cpupmu.ko" apply=1 && dmesg | grep "cheip-cpupmu after" | tail -8 ;;
	on) shift; for c in "$@"; do s=$(state_of "$c"); [ -n "$s" ] || { echo "cpu$c: no cpu-sleep state"; exit 1; }; echo 0 > "$s/disable"; echo "cpu$c: on"; done ;;
	off) for s in /sys/devices/system/cpu/cpu*/cpuidle/state*; do [ "$(cat "$s/name")" = cpu-sleep ] && echo 1 > "$s/disable"; done; echo off ;;
	show) for c in /sys/devices/system/cpu/cpu[0-9]*; do s=$(state_of "${c##*cpu}"); [ -n "$s" ] && echo "${c##*/}: cpu-sleep disable=$(cat "$s/disable") usage=$(cat "$s/usage") time=$(cat "$s/time")us"; done ;;
	load) end=$(($(date +%s) + ${2:-60})); n=$(nproc)
		while [ "$(date +%s)" -lt "$end" ]; do
			i=0; while [ $i -lt "$n" ]; do (j=0; while [ $j -lt 20000 ]; do j=$((j+1)); done) & i=$((i+1)); done; wait; sleep 0.3
		done; echo "load done, still alive" ;;
	*) sed -n 2,15p "$0"; exit 2 ;;
esac
