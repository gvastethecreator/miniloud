"""Focused regression for the shared reference peak measurement."""

import unittest
from unittest.mock import patch

import numpy as np

from . import metrics


class TruePeakTest(unittest.TestCase):
    def test_lower_grid_peak_can_have_the_higher_fitted_vertex(self):
        # The 1.0 peak is symmetric. The negative 0.999 peak fits to 1.011005.
        reconstructed = np.array([0, 0.9, 1, 0.9, 0, -0.9, -0.999, -0.998, 0])
        audio = np.zeros((1, 3))
        expected_db = 20 * np.log10(1.011005)
        for measure, resampler, output in (
            (metrics.true_peak_db, "resample_poly", reconstructed[None, :]),
            (metrics.true_peak_fft_db, "resample", reconstructed),
        ):
            with self.subTest(meter=measure.__name__):
                with patch.object(metrics.sps, resampler, return_value=output):
                    self.assertAlmostEqual(measure(audio), expected_db, places=12)


if __name__ == "__main__":
    unittest.main()
