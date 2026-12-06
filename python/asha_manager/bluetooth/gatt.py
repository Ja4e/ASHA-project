import concurrent.futures
import threading
from concurrent.futures import ThreadPoolExecutor
from concurrent.futures import TimeoutError as FutTimeoutError


class GATTOperationBatcher:
    def __init__(self, settings, logger, batch_per_call_timeout: float):
        self.settings = settings
        self.logger = logger
        # GATT.MAX_CONCURRENT is validated (1..32) by GattManagerSettings; an
        # invalid direct value is refused by the executor, not replaced by 1.
        self.executor = ThreadPoolExecutor(max_workers=settings.max_concurrent)
        self._batch_per_call_timeout = batch_per_call_timeout
        self._shutdown = False

    def batch_gatt(self, devices, task_callback, per_call_timeout=None):
        if self._shutdown:
            # Post-shutdown call (embeddings/tests, or a caller that raced
            # the manager's stop()): refuse instead of submitting into a
            # closed executor -- ThreadPoolExecutor.submit would raise
            # RuntimeError('cannot schedule new futures after shutdown').
            if self.logger is not None:
                self.logger.debug("GATT batch refused: batcher shut down")
            return
        if per_call_timeout is None:
            per_call_timeout = self._batch_per_call_timeout
        stop_event = threading.Event()
        try:
            futures = [
                self.executor.submit(task_callback, mac, name, dtype, stop_event, per_call_timeout)
                for mac, name, dtype in devices
            ]
        except RuntimeError:
            # Residual race: shutdown() landed between the flag check and
            # the submit.  Same refusal contract as above; nothing ran.
            if self.logger is not None:
                self.logger.debug("GATT batch refused: executor shut down during submit")
            return
        timeout = self.settings.batch_timeout
        try:
            for f in concurrent.futures.as_completed(futures, timeout=timeout):
                try:
                    f.result()
                except Exception as e:
                    self.logger.error("GATT batch error: %s", e, exc_info=True)
        except FutTimeoutError:
            self.logger.error("GATT batch timed out after %s seconds", timeout)
            stop_event.set()
            for f in futures:
                f.cancel()
        except Exception as e:
            self.logger.error("GATT batch unexpected error: %s", e, exc_info=True)

    def shutdown(self):
        if self._shutdown:
            return
        self._shutdown = True
        # cancel_futures was added in Python 3.9; the fallback for older
        # versions is unreachable under requires-python >= 3.10
        try:
            self.executor.shutdown(wait=False, cancel_futures=True)
        except TypeError:
            self.executor.shutdown(wait=False)
