"""Phase-synchronized absolute joint targets sampled on the simulation clock."""
from dataclasses import dataclass
from math import isfinite
from struct import pack, unpack


def _f32(value):
    try:
        return unpack('f', pack('f', value))[0]
    except (OverflowError, TypeError) as error:
        raise ValueError('Joint coordinates must fit the native f32 range') from error


@dataclass(frozen=True)
class JointPhase:
    start_time: float
    start: tuple[float, ...]
    delta: tuple[float, ...]
    duration: float
    slew_rates: tuple[float, ...]

    @classmethod
    def begin(cls, start_time, applied, goal, speed):
        """Use the previous native commanded coordinates as the start of the segment."""
        start = tuple(map(_f32, applied))
        end = tuple(map(_f32, goal))
        if not start or len(start) != len(end):
            raise ValueError('Start and goal must share a nonempty joint layout')
        if speed <= 0 or not all(map(isfinite, (*start, *end, start_time, speed))):
            raise ValueError('Joint phase needs finite coordinates, time and positive speed')
        delta = tuple(b - a for a, b in zip(start, end, strict=True))
        duration = max(map(abs, delta)) / speed
        if not isfinite(duration):
            raise ValueError('Motion duration exceeds the finite simulation clock')
        # Native slew accepts positive limits for stationary coordinates too.
        rates = tuple(min(speed, abs(d) / duration) if d else speed for d in delta)
        return cls(start_time, start, delta, duration, rates)

    def sample(self, sim_time):
        if not isfinite(sim_time) or sim_time < self.start_time - 1e-10:
            raise ValueError('Sample precedes the phase or uses an invalid simulation time')
        s = min(1., max(0., (sim_time - self.start_time) / self.duration)) if self.duration else 1.
        return s, [a + d * s for a, d in zip(self.start, self.delta, strict=True)]
