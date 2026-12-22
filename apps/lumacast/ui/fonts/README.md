Inter (SIL Open Font License 1.1, see LICENSE-Inter.txt), cut down to the characters
LumaCast needs to keep the app small: Latin, Greek, Cyrillic, punctuation and a few symbols.
Other scripts fall back to the system's fonts. Made with fontTools:

    pyftsubset Inter-<Weight>.otf --unicodes="U+0020-007E,U+00A0-024F,U+0370-03FF,U+0400-04FF,U+2010-2027,U+2030-203A,U+20AC,U+2122,U+2190-2195,U+00D7,U+25CF,U+2026" \
        --layout-features='kern,liga,calt,ccmp,locl,mark,mkmk'
