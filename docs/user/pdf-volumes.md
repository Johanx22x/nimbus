<!--
SPDX-FileCopyrightText: 2026 The Nimbus contributors
SPDX-License-Identifier: GPL-3.0-or-later
-->

# PDF volumes

Nimbus reads manga volumes stored as PDF files, alongside CBZ, EPUB and
folders of images. Put them in your library folder like any other
volume, for example `Example Manga/Example Manga v01.pdf`. Downloads
that hold PDFs are selected and placed in your library too.

## How pages are shown

- **Scanned pages** (one image per page, the usual case) are shown
  exactly as stored, without any loss of quality, and open quickly.
- **Other pages** (drawings, text, covers made of shapes, and scans in
  formats such as JPEG 2000 or black-and-white fax images) are drawn by
  Nimbus at about the size of a 300 dpi scan.
- The first page is the volume's cover. Pages come in the order the
  PDF lists them.

## What does not work

- **Password-protected PDFs** do not open, even ones that open without
  asking for a password elsewhere. Nimbus says the PDF is
  password-protected. There is no way to enter a password yet.
- **Text in fonts the PDF does not include** is not drawn. Manga
  volumes almost never rely on such text: their words are part of the
  page images.
- **Comments, links and form fields** on a page are not shown.
- **Zooming in** on a drawn page enlarges the drawn image; it is not
  drawn again more sharply yet.

## Limits

To keep a damaged or hostile file from freezing Nimbus or filling its
memory, a PDF is refused when it is larger than 1 GiB, has more than
5000 pages, or holds compressed data that expands far beyond what real
volumes do. A page that takes longer than 10 seconds to draw, or whose
images are larger than the reader allows, shows an error in its place;
the other pages stay readable.
