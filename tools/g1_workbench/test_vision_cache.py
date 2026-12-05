"""Finite CPU checks for cache lifecycle and safe fallback, without a model load."""
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import torch
from vision_cache import cached_images


class Encoder(torch.nn.Module):
    def __init__(self):
        super().__init__()
        self.vision_model=torch.nn.Sequential(torch.nn.Linear(4,4,bias=False),torch.nn.Dropout(.2))
        self.connector=torch.nn.Linear(4,4,bias=False)
        self.requires_grad_(False);self.eval();self.calls=0

    def get_vlm_model(self):return self

    def embed_image(self,image):
        self.calls+=1
        return self.connector(self.vision_model(image.to(dtype=self.connector.weight.dtype)))


class CacheLifecycle(unittest.TestCase):
    def setUp(self):
        torch.manual_seed(31);self.encoder=Encoder()
        self.policy=SimpleNamespace(model=SimpleNamespace(vlm_with_expert=self.encoder),config=SimpleNamespace(recipe='CPU mechanism fixture'))
        # Exercise the exact cache mechanism with a tiny frozen encoder. The
        # production resolver separately admits only the pinned upstream class.
        resolver=patch('vision_cache._resolve_owner',return_value=(self.encoder,None))
        resolver.start();self.addCleanup(resolver.stop)

    def test_hit_preserves_output_dtype_and_does_not_alias_cpu_storage(self):
        image=torch.ones(1,4);reference=self.encoder.embed_image(image)
        with cached_images(self.policy,budget_mib=1) as cache:
            miss=self.encoder.embed_image(image);hit=self.encoder.embed_image(image.clone())
            self.assertTrue(torch.equal(reference,miss));self.assertTrue(torch.equal(reference,hit))
            self.assertEqual(hit.dtype,reference.dtype)
            hit.add_(100)
            self.assertTrue(torch.equal(self.encoder.embed_image(image),reference))
            self.assertEqual(cache.stats()['hits'],2);self.assertEqual(cache.stats()['misses'],1)
            self.assertEqual(self.encoder.calls,2)
        metrics=cache.stats()
        self.assertEqual(metrics['current_bytes'],0);self.assertGreater(metrics['peak_bytes'],0)
        self.assertFalse(metrics['active']);self.assertNotIn('embed_image',vars(self.encoder))
        self.assertNotIn('_dorobot_cached_images',vars(self.encoder))

    def test_pixels_and_dtype_are_separate_keys(self):
        with cached_images(self.policy,budget_mib=1) as cache:
            a=self.encoder.embed_image(torch.ones(1,4))
            b=self.encoder.embed_image(torch.ones(1,4,dtype=torch.float64))
            self.encoder.embed_image(torch.zeros(1,4))
            self.assertTrue(torch.equal(a,b));self.assertEqual(a.dtype,torch.float32)
            self.assertEqual(cache.stats()['misses'],3);self.assertEqual(cache.stats()['entries'],3)

    def test_budget_is_bounded_and_lru_eviction_is_observable(self):
        image=torch.ones(65536,4)  # One output is exactly one MiB.
        with cached_images(self.policy,budget_mib=1) as cache:
            self.encoder.embed_image(image);self.encoder.embed_image(image+1)
            self.assertEqual(cache.stats()['entries'],1)
            self.assertEqual(cache.stats()['current_bytes'],1024**2)
            self.assertEqual(cache.stats()['evictions'],1)
            self.encoder.embed_image(image)
            self.assertEqual(cache.stats()['misses'],3);self.assertEqual(cache.stats()['evictions'],2)
            cache.clear()
            self.assertEqual(cache.stats()['current_bytes'],0)
            self.assertEqual(cache.stats()['peak_bytes'],1024**2)
            self.assertTrue(cache.stats()['active'])

    def test_exception_restores_original_method_and_clears_data(self):
        with self.assertRaisesRegex(RuntimeError,'fixture failure'):
            with cached_images(self.policy,budget_mib=1) as cache:
                self.encoder.embed_image(torch.ones(1,4))
                raise RuntimeError('fixture failure')
        self.assertNotIn('embed_image',vars(self.encoder));self.assertEqual(cache.stats()['current_bytes'],0)
        self.assertGreater(cache.stats()['peak_bytes'],0)

    def test_trainable_and_active_dropout_paths_are_not_cached(self):
        self.encoder.connector.weight.requires_grad_(True)
        with cached_images(self.policy,budget_mib=1) as trainable:
            self.assertFalse(trainable.stats()['active'])
            self.assertIn('trainable',trainable.stats()['disabled_reason'])
            self.assertTrue(self.encoder.embed_image(torch.ones(1,4)).requires_grad)
        self.encoder.requires_grad_(False);self.encoder.vision_model[1].train()
        with cached_images(self.policy,budget_mib=1) as dropout:
            self.assertFalse(dropout.stats()['active'])
            self.assertIn('dropout',dropout.stats()['disabled_reason'])

    def test_runtime_input_gradients_disable_cache_without_losing_the_graph(self):
        with cached_images(self.policy,budget_mib=1) as cache:
            self.encoder.embed_image(torch.ones(1,4))
            image=torch.ones(1,4,requires_grad=True)
            self.encoder.embed_image(image).sum().backward()
            self.assertIsNotNone(image.grad);self.assertFalse(cache.stats()['active'])
            self.assertIn('gradients',cache.stats()['disabled_reason'])
            self.assertEqual(cache.stats()['current_bytes'],0)

    def test_changed_frozen_weights_disable_before_a_stale_hit(self):
        image=torch.ones(1,4)
        with cached_images(self.policy,budget_mib=1) as cache:
            old=self.encoder.embed_image(image)
            with torch.no_grad():self.encoder.connector.weight.add_(1)
            changed=self.encoder.embed_image(image)
            self.assertFalse(torch.equal(old,changed));self.assertFalse(cache.stats()['active'])
            self.assertIn('changed',cache.stats()['disabled_reason'])
            self.assertEqual(cache.stats()['current_bytes'],0)

    def test_replaced_module_uses_its_original_new_gradient_path(self):
        with cached_images(self.policy,budget_mib=1) as cache:
            self.encoder.embed_image(torch.ones(1,4))
            self.encoder.connector=torch.nn.Linear(4,4,bias=False)
            output=self.encoder.embed_image(torch.ones(1,4))
            self.assertTrue(output.requires_grad)
            self.assertFalse(cache.stats()['active'])
            self.assertIn('replaced',cache.stats()['disabled_reason'])
            self.assertEqual(cache.stats()['current_bytes'],0)

    def test_trainable_branch_after_the_encoder_retains_its_gradient(self):
        projection=torch.nn.Linear(4,4);image=torch.ones(1,4);state=torch.ones(1,4)
        (self.encoder.embed_image(image)+projection(state)).square().sum().backward()
        reference=projection.weight.grad.clone();projection.zero_grad(set_to_none=True)
        with cached_images(self.policy,budget_mib=1):
            self.encoder.embed_image(image)
            (self.encoder.embed_image(image)+projection(state)).square().sum().backward()
        self.assertTrue(torch.equal(reference,projection.weight.grad))


class Configuration(unittest.TestCase):
    def test_zero_budget_is_a_noop_even_without_a_policy(self):
        with cached_images(None,budget_mib=0) as cache:self.assertFalse(cache.stats()['active'])
        self.assertEqual(cache.stats()['peak_bytes'],0)
        self.assertIn('zero',cache.stats()['disabled_reason'])

    def test_unknown_owner_safely_disables_and_invalid_budgets_are_rejected(self):
        with cached_images(SimpleNamespace(),budget_mib=1) as cache:
            self.assertIn('verified upstream',cache.stats()['disabled_reason'])
        for budget in (-1,True,1.5):
            with self.subTest(budget=budget),self.assertRaises(ValueError):cached_images(None,budget_mib=budget)


if __name__=='__main__':unittest.main()
