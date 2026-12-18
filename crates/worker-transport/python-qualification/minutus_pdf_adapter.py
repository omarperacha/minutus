# SPDX-License-Identifier: Apache-2.0
"""Supply the qualified pdf2image commands with the supervisor's bounded results."""

from pathlib import Path
import re
import subprocess


def install(input_path):
    from pdf2image import pdf2image

    support = Path('support')
    info = (support / 'pdfinfo').read_bytes()
    match = re.search(rb'^Pages:\s*([1-4])\s*$', info, re.MULTILINE)
    if match is None:
        raise ValueError('PDF rendering supports one to four pages in this runtime')
    count = match[1].decode('ascii')

    class CompletedPopplerCall:
        def __init__(self, command, *, stdout, stderr, env=None, startupinfo=None):
            if stdout != subprocess.PIPE or stderr != subprocess.PIPE or startupinfo is not None:
                raise ValueError('Unsupported PDF render options')
            if command == ['pdfinfo', input_path]:
                self.result = (info, b'')
            elif command == ['pdftoppm', '-v']:
                self.result = (b'', b'pdftoppm version 25.04.0\n')
            elif command == ['pdftoppm', '-r', '200', input_path, '-f', '1', '-l', count]:
                self.result = ((support / 'pages.ppm').read_bytes(), b'')
            else:
                raise ValueError('Unsupported PDF render command')

        def communicate(self, timeout=None):
            return self.result

    pdf2image.Popen = CompletedPopplerCall
