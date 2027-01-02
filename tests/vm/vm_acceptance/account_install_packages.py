"""
Uses the signed package store for the sudo-flow fixture; preparation resolves and warms
the closure so the checked command runs the real installer offline against sealed archives.
"""
from __future__ import annotations

from contextlib import contextmanager
import shlex
import socketserver
import threading
from urllib.parse import urlsplit

import host_requirements
from .configuration import ROOT
from .guest_recipes import selected_guest_recipe


def archive_targets(output: str, port: int, *, backend: str) -> tuple[str, ...]:
    targets = []
    for line in output.splitlines():
        if not (line.startswith("'") if backend == "dpkg" else line.startswith("http://")):
            continue
        fields = shlex.split(line)
        if not fields:
            continue
        url = urlsplit(fields[0])
        if url.scheme != "http" or url.netloc != f"10.0.2.2:{port}" or url.query or url.fragment:
            raise ValueError("the install fixture resolved an archive outside its pinned store")
        targets.append(url.path)
        if len(targets) > 4096:
            raise ValueError("the install fixture's dependency closure exceeds its bound")
    return tuple(dict.fromkeys(targets))


@contextmanager
def install_packages(guest, *, deadline):
    recipe = selected_guest_recipe()
    requirements = host_requirements.load(ROOT, profile=recipe.name)
    # `sudo make run-fast` from a checkout installs the development requirements too.
    packages = requirements.names_for_needs(
        package.need_id for package in requirements.in_tiers(host_requirements.tiers_for("development")))
    with recipe.account_install_package_store(guest.work / "account-install-packages.log", packages) as (connection, setup):
        class Handler(socketserver.StreamRequestHandler):
            def handle(self):
                self.request.settimeout(deadline.remaining)
                connection().serve(self.rfile, self.wfile.write)

        with socketserver.ThreadingTCPServer(("127.0.0.1", 0), Handler) as server:
            worker = threading.Thread(target=server.serve_forever, name="account-install-package-store")
            worker.start()
            configured = False
            try:
                # Mark before setup so a partial source update is restored too.
                configured = True
                guest.ssh(setup(server.server_address[1]))
                names = " ".join(shlex.quote(package) for package in packages)
                resolved = guest.ssh(recipe.account_install_resolution_command(names))
                targets = archive_targets(resolved.stdout, server.server_address[1], backend=requirements.backend)
                # Fetch-and-seal runs here on the trusted host, before any
                # measured make command or compilation assertion starts.
                connection().prefetch(targets)
                yield
            finally:
                try:
                    if configured:
                        guest.ssh(recipe.account_install_store_restore_command(), check=False)
                finally:
                    server.shutdown()
                    worker.join()
