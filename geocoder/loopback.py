"""Run a local release binary on an ephemeral port for HTTP probes."""

from contextlib import contextmanager
from pathlib import Path
import subprocess

RELEASE = Path(__file__).resolve().parent / "target/release"


@contextmanager
def service(directory, *, native=False):
    command = (
        [RELEASE / "examples/og_reference", directory / "pack"]
        if native else
        [RELEASE / "cardinal-geocoder", "serve", "--dir", directory, "--bind", "127.0.0.1:0"]
    )
    with subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                          text=True) as server:
        try:
            for line in server.stdout:
                if line.startswith(("Listening on ", "Serving ")):
                    host = line.split()[-1].removeprefix("http://")
                    if host.startswith("127.0.0.1:"):
                        yield host
                        return
                print(line.rstrip())
            raise RuntimeError(f"{command[0]} did not start")
        finally:
            server.terminate()
            try:
                server.wait(timeout=5)
            except subprocess.TimeoutExpired:
                server.kill()
