"""Report milliseconds and paired percentage changes for each scene and mode."""
import csv
from statistics import median

for series in ("time", "move"):
    readings = {}
    for run in ("", "2", "3"):
        with open(series + run + ".csv", newline="") as file:
            for scene, frame, mode, micros in csv.reader(file):
                key = (scene, run, int(frame), int(mode))
                assert key not in readings and int(micros) > 0
                readings[key] = int(micros)
    assert len(readings) == 480
    for scene in ("raster-planet", "raster-pole"):
        for mode in range(5):
            samples = []
            ratios = []
            for run in ("", "2", "3"):
                for frame in range(16):
                    t = readings[scene, run, frame, mode]
                    samples.append(t / 1000)
                    ratios.append(t / readings[scene, run, frame, 0])
            print(series, scene, mode, f"{median(samples):.3f} ms", f"{median(ratios) - 1:+.1%}")
