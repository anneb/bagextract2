# bagextract2 — BAG 2.0 extract naar GeoPackage (Rust)

Converteert het Kadaster BAG 2.0 extract (XML) in één stap naar een GeoPackage.
Geïnspireerd op [bagextract](../bagextract) (Node.js, XML → PostGIS SQL), maar:

* één binary, geen Node/PostgreSQL nodig;
* output is direct een `.gpkg` (inclusief ruimtelijke R-tree indexen en attribuut-indexen),
  te openen in QGIS, GDAL/ogr2ogr, DuckDB spatial, enz.;
* parsen gebeurt parallel over alle cores: elk XML-deelbestand in de zips is één taak,
  iedere thread leest zelf uit de zip (eigen file handle), en één writer-thread
  schrijft alles in één SQLite-transactie weg.

## Downloaden

Kant-en-klare binaries staan bij de [releases](https://github.com/anneb/bagextract2/releases): Linux (statisch,
x86_64 en aarch64), Windows (x86_64) en macOS (Intel en Apple Silicon). Uitpakken en `bagextract2` starten; er
hoeft niets anders geïnstalleerd te worden.

De binaries worden op GitHub Actions gebouwd uit de getagde commit (`.github/workflows/release.yml`). Controleren:

```bash
sha256sum -c SHA256SUMS --ignore-missing          # checksum
gh attestation verify bagextract2-<versie>-<target>.tar.gz --repo anneb/bagextract2   # gebouwd door deze workflow
```

Een nieuwe release maken: versie in `Cargo.toml` ophogen, committen, en een tag pushen
(`git tag v0.2.0 && git push origin v0.2.0`).

## Bouwen

```bash
cargo build --release
```

Windows-build (cross-compile vanuit Linux/WSL, levert één losse `.exe` zonder DLL's):

```bash
rustup target add x86_64-pc-windows-gnu
cargo install cargo-zigbuild
pip install ziglang            # C-compiler voor SQLite en ring
cargo zigbuild --release --target x86_64-pc-windows-gnu
# -> target/x86_64-pc-windows-gnu/release/bagextract2.exe
```

Op Windows zelf kan ook gewoon `cargo build --release` (met de MSVC-toolchain).

## Gebruik

```bash
# extract automatisch downloaden (naar ./intermediate) en converteren
./target/release/bagextract2 --download -o bag.gpkg

# zelf gedownload lvbag-extract-nl.zip: de binnenste zips worden uitgepakt naar ./intermediate
./target/release/bagextract2 lvbag-extract-nl.zip -o bag.gpkg

# of een map waarin de binnenste zips (9999PND08112026.zip, ...) al staan
./target/release/bagextract2 /pad/naar/intermediate -o bag.gpkg

# compacte variant: de meest gebruikte data, ongeveer de helft kleiner
./target/release/bagextract2 --download --compact -o bag_compact.gpkg

# complete kopie van de BAG (alle historie, alle statussen) + views *_actueel
./target/release/bagextract2 --download --compleet -o bag_compleet.gpkg
```

`--download` slaat de download over als `lvbag-extract-nl.zip` in de workdir al even groot is als het bestand bij PDOK.

| optie | betekenis |
|---|---|
| `-o, --output` | output GeoPackage (standaard `bag.gpkg`) |
| `-f, --force` | bestaande output overschrijven |
| `--download` | download het actuele extract van PDOK (in plaats van een invoerpad) |
| `--url` | andere download-URL |
| `--compleet` | complete kopie: alle voorkomens en statussen, plus views `<tabel>_actueel` |
| `--historie` | alleen: alle voorkomens (historie) opnemen |
| `--niet-bestaand` | alleen: ook gesloopte / ingetrokken / niet gerealiseerde / ten onrechte opgevoerde objecten |
| `--peildatum YYYY-MM-DD` | datum voor "actueel" (standaard: datum van het extract) |
| `--geen-adres` | geen tabel `adres` aanmaken |
| `--compact` | compacte variant: alleen de meest gebruikte data, ongeveer de helft kleiner (niet samen met `--compleet`) |
| `--geen-gemeentenamen` | gemeentenamen niet bij PDOK ophalen (tabel `gemeente` bevat dan alleen codes) |
| `--alleen pnd,vbo,...` | alleen bepaalde objecttypen (`pnd,vbo,num,opr,wpl,lig,sta,gwr`) |
| `-j, --threads N` | aantal parser-threads (standaard: alle cores) |
| `--workdir DIR` | map voor download en uitgepakte zips (standaard `./intermediate`) |

## Drie varianten

| | `--compact` | standaard | `--compleet` |
|---|---|---|---|
| bedoeld voor | de meest gebruikte data | het actuele BAG-model | alle BAG-queries, ook historie |
| voorkomens | actueel, bestaand of te bouwen | actueel, bestaand of te bouwen | alle, met views `*_actueel` |
| grootte (extract 2026-11-08) | 8,0 GB | 15,5 GB | 31,3 GB |
| tijd (32 cores) | ongeveer 5 min | 5–10 min | 10–18 min |
| `pand`, `ligplaats`, `standplaats`, `woonplaats` | ✓ | ✓ | ✓ |
| `adres` (alleen actueel) | ✓ | ✓ | ✓ |
| `openbareruimte`, `gemeente`, `gemeente_woonplaats` | ✓ | ✓ | ✓ |
| `verblijfsobject`, `nummeraanduiding` | – (inhoud in `adres`) | ✓ | ✓ |
| `verblijfsobjectpand`, `verblijfsobjectgebruiksdoel`, `adresseerbaarobjectnevenadres` | – (inhoud in `adres`) | ✓ | ✓ |

De tijden hangen af van de machine en wat er verder draait. De tijd zit vooral in het schrijven en
indexeren van de GeoPackage; dat kan maar één schrijfthread doen.

**Standaard (actueel):** alleen voorkomens die op de peildatum geldig zijn
(`begin <= peildatum < eind`), en alleen objecten die bestaan of nog gebouwd gaan
worden. Het volledige BAG-model van de actuele stand.

**`--compleet`:** de hele BAG, alle voorkomens en alle statussen. Daarnaast zijn er
views `pand_actueel`, `verblijfsobject_actueel`, `nummeraanduiding_actueel` enz. met
precies dezelfde selectie als de standaardvariant. In QGIS/GDAL zijn deze views net zo
snel als tabellen: GDAL gebruikt automatisch de ruimtelijke index van de onderliggende tabel.

**`--compact`:** dezelfde actuele selectie als de standaardvariant, maar zonder de grote tabellen
zonder geometrie, waarvan de inhoud al in `adres` staat: `verblijfsobject`, `nummeraanduiding`,
`verblijfsobjectgebruiksdoel`, `verblijfsobjectpand` en `adresseerbaarobjectnevenadres`. Er blijven over:
`pand`, `adres`, `woonplaats`, `ligplaats`, `standplaats`, `openbareruimte`, `gemeente` en `gemeente_woonplaats`.
Ongeveer 8 GB in plaats van 15,5 GB. Voor bijzonder gebruik (historie, documentgegevens, alle BAG-relaties)
is `--compleet` bedoeld.

Wat er in `--compact` ontbreekt ten opzichte van de standaardvariant (extract 2026-11-08):

* begin- en einddatum, documentnummer, documentdatum en `geconstateerd` van verblijfsobjecten en nummeraanduidingen;
* 10 verblijfsobjecten (in gebruik) waarvan het hoofdadres is ingetrokken, en 6 nummeraanduidingen
  (uitgegeven) waarvan het object is ingetrokken. Dat zijn inconsistenties in de BAG zelf;
* 3.062 verwijzingen van een verblijfsobject naar een ingetrokken nevenadres;
* een geïndexeerde koppeling verblijfsobject ↔ pand. `adres.pandidentificatie` heeft een index, maar
  33.030 verblijfsobjecten liggen in meer dan één pand; daar is het een komma-gescheiden lijst.

`adres` heeft één rij per adres. Een verblijfsobject met nevenadressen staat er dus meer dan eens in;
verblijfsobjecten tel je met `WHERE ishoofdadres`.

Een *view* in een GeoPackage is een opgeslagen query (SQLite `CREATE VIEW`) die in
`gpkg_contents` als laag is aangemeld. Er staat geen extra data in; het filter wordt
bij het lezen toegepast.

### Welke statussen tellen als "bestaand of te bouwen"?

| object | wél opgenomen | niet opgenomen |
|---|---|---|
| pand | Bouwvergunning verleend, Bouw gestart, Pand in gebruik (niet ingemeten), Pand in gebruik, Verbouwing pand, Pand buiten gebruik, Sloopvergunning verleend | Niet gerealiseerd pand, Pand gesloopt, Pand ten onrechte opgevoerd |
| verblijfsobject | Verblijfsobject gevormd, Verblijfsobject in gebruik (niet ingemeten), Verblijfsobject in gebruik, Verbouwing verblijfsobject, Verblijfsobject buiten gebruik | Niet gerealiseerd verblijfsobject, Verblijfsobject ingetrokken, Verblijfsobject ten onrechte opgevoerd |
| nummeraanduiding, openbare ruimte | Naamgeving uitgegeven | Naamgeving ingetrokken |
| woonplaats | Woonplaats aangewezen | Woonplaats ingetrokken |
| ligplaats, standplaats | Plaats aangewezen | Plaats ingetrokken |
| gemeente-woonplaats | definitief | voorlopig |

De lijsten staan in `Kind::niet_bestaand_status()` in `src/parse.rs`.

Deze selectie is gelijk aan wat Kadaster een **huidig** voorkomen noemt: een *actueel*
voorkomen (actief en geldig op de peildatum) zonder eindstatus. De statuslijsten hierboven
zijn identiek aan die in de [Praktijkhandleiding BAG](https://imbag.github.io/praktijkhandleiding/artikelen/welke-populatie-van-objecten-wordt-geselecteerd-in-de-berekeningen-in-het-Kwaliteitsdashboard).

Geldigheid: `beginGeldigheid <= peildatum` en (`eindGeldigheid` leeg of `> peildatum`).
De einddatum telt dus niet mee. Bij meerdere mutaties op één dag krijgen de tussenliggende
voorkomens begin = eind en zijn ze nooit geldig; alleen het laatste voorkomen van die dag telt.
Inactieve en niet-BAG-voorkomens staan niet in de gewone objectbestanden, maar in de aparte zips
`9999Inactief…` en `9999NietBag…`, die bagextract2 niet inleest
([Geoforum, antwoord Kadaster](https://geoforum.nl/t/lv-bag-extract-inactief-nietbag-en-inonderzoek-zip-bestanden/5661)).

## Tabellen

| tabel | geometrie | inhoud |
|---|---|---|
| `adres` | POINT `geopunt` | alle actuele hoofd- én nevenadressen van bestaande/te bouwen verblijfsobjecten, ligplaatsen en standplaatsen: straat, huisnummer, huisletter, toevoeging, postcode, woonplaats, gemeentecode, gemeentenaam, provincie, gebruiksdoel, oppervlakte, pand-id, status. Bij lig-/standplaatsen is het punt het zwaartepunt van het vlak |
| `pand` | POLYGON `geovlak` | panden, bouwjaar, status |
| `verblijfsobject` | POINT `geopunt` | hoofdadres, status, oppervlakte, `gebruiksdoel` en `pandidentificatie` (komma-gescheiden tekst). Heeft een VBO alleen een vlak, dan is het punt het zwaartepunt daarvan |
| `verblijfsobjectgebruiksdoel` | – | één rij per gebruiksdoel: `identificatie`, begin/eind, `verblijfsobjectstatus`, `gebruiksdoelverblijfsobject` |
| `verblijfsobjectpand` | – | één rij per gerelateerd pand: `identificatie`, begin/eind, `verblijfsobjectstatus`, `gerelateerdpand` |
| `adresseerbaarobjectnevenadres` | – | nevenadressen van VBO, ligplaats en standplaats: `identificatie`, begin/eind, `typeadresseerbaarobject`, `nevenadres` |
| `nummeraanduiding` | – | postcode, huisnummer, huisletter, toevoeging, status, type, openbare ruimte, woonplaats |
| `openbareruimte` | – | straatnamen, status, type |
| `woonplaats` | MULTIPOLYGON `geovlak` | woonplaatsen |
| `ligplaats`, `standplaats` | POLYGON `geovlak` | met hoofdadres en status |
| `gemeente_woonplaats` | – | relatie woonplaats ↔ gemeente |
| `gemeente` | – | `gemeentecode`, `gemeentenaam`, `provinciecode`, `provincienaam` |

Statussen en typen staan er als tekst in, zoals in de BAG (bijvoorbeeld `pandstatus = 'Pand in gebruik'`).

`gemeente`: de codes komen uit de BAG (`gemeente_woonplaats`), de namen en provincies uit
[PDOK Bestuurlijke Gebieden](https://api.pdok.nl/kadaster/bestuurlijkegebieden/ogc/v1) (Kadaster). Die worden
tijdens de conversie opgehaald. Met `--geen-gemeentenamen`, of zonder internet, blijven de namen leeg. PDOK levert
alleen de huidige gemeenten, dus in de `--compleet`-variant hebben opgeheven gemeenten geen naam.

`adres` is een echte tabel en geen view. Een view met vier joins over 10 miljoen rijen is te traag
om in QGIS te verkennen, en zo heeft `adres` een eigen ruimtelijke index. Ook in de `--compleet`-variant
bevat `adres` alleen de actuele selectie.

In de `--compleet`-variant is er per tabel ook een view `<tabel>_actueel`. Die heeft dezelfde extent als
de tabel en een eigen aantal in `gpkg_ogr_contents`, zodat programma's als QGIS en gdal3.js niets hoeven te
tellen of door te rekenen.

Alle geometrieën zijn 2D in EPSG:28992 (RD New). Datums zijn GeoPackage `DATE` (`YYYY-MM-DD`).
Elke tabel staat aaneengesloten in het bestand. Dat maakt het efficiënt om één tabel via HTTP te lezen
(bijvoorbeeld met GDAL `/vsicurl/`).

Voorbeeld:

```sql
SELECT openbareruimtenaam, huisnummer, huisletter, huisnummertoevoeging, postcode,
       woonplaatsnaam, gemeentenaam, provincienaam, gebruiksdoel, oppervlakte, adresseerbaarobjectstatus
FROM adres WHERE postcode = '6131BE' ORDER BY huisnummer;
```

## Verschillen met bagextract (PostGIS)

De tabellen hebben dezelfde namen en kolommen als het oude PostGIS-schema van bagextract. Bestaande SQL
werkt dus grotendeels zonder aanpassing. Verschillen:

| oud (PostGIS) | nieuw (GeoPackage) |
|---|---|
| kolom `id` | `fid` |
| `verblijfsobject.geovlak` | vervallen; `geopunt` is het zwaartepunt als er geen punt is |
| statussen als PostgreSQL-enum | tekst |
| views `pandactueel`, `pandactueelbestaand`, … | standaardvariant: de tabellen zelf zijn al actueel en bestaand; `--compleet`: `pand_actueel`, … |
| `postprocess.sql` (indexen, views) | niet nodig, zit al in de GeoPackage |
| geen `adres`- en `gemeente`-tabel | `adres` en `gemeente` |

## Opbouw

* `src/parse.rs` — streaming XML parser (quick-xml), één record per BAG-voorkomen, filter op peildatum/status
* `src/geom.rs` — GML posList → GeoPackage geometry blob (WKB), zwaartepunt
* `src/gpkg.rs` — GeoPackage schema, inserts, R-tree + triggers (`ST_MinX` e.d. worden als SQLite-functies geregistreerd), views, tabel `adres`
* `src/main.rs` — CLI, download, zips zoeken/uitpakken, rayon thread pool, writer
