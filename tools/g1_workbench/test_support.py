"""Resource opt-in for workbench tests that allocate a real GPU or train a model."""
import os
import unittest

GPU_TEST_ENV='NEXUS_RUN_GPU_TESTS'
GPU_TEST_REASON=f'Real GPU/training integration requires an exclusive reservation and {GPU_TEST_ENV}=1'


def requires_gpu_test(test):
    # A built/current executable is availability, never permission to use GPU.
    return unittest.skipUnless(os.environ.get(GPU_TEST_ENV)=='1',GPU_TEST_REASON)(test)
