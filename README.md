# winFinder

Windows x64용 듀얼 패널 파일 탐색기입니다. Rust + `eframe`/`egui`로 작성되었습니다.

## 주요 기능

- **빠른 파일 목록**: Windows `FindFirstFileExW` 배치 API(`FindExInfoBasic`, `FIND_FIRST_EX_LARGE_FETCH`) 사용, 가상화 리스트로 수만 개 항목도 부드럽게 표시
- **재귀 검색**: 상단에서 현재 폴더를 검색에 등록하면 모든 하위 폴더가 포함됩니다. 왼쪽의 즐겨찾기·검색 폴더·드라이브 구역은 높이 조절과 개별 스크롤을 지원합니다.
- **파일 검색 / 문서 내용 검색**: 각각 독립 창에서 검색합니다. 파일 검색에서 파일명, 폴더명, 전체 경로를 선택할 수 있으며 한글 초성을 지원합니다. 본문 검색은 텍스트, DOCX, XLSX, PPTX, PDF를 색인합니다.
  - 검색 결과는 Name, Status, Date Modified, Type, Folder Path 열로 표시됩니다. Status는 메인 목록과 같은 OneDrive 아이콘을 사용합니다. 열 경계를 드래그해 너비를 바꾸고 헤더를 클릭해 전체 결과를 정렬합니다. 오른쪽 폴더 아이콘으로 경로를 복사하면 잠시 체크 표시가 나타납니다. 방향키로 행을 선택한 뒤 `Space`로 미리봅니다.
- **메일 검색**은 등록 폴더의 하위까지 PST를 찾고 발신자·수신자·제목·본문·첨부 이름과 지원 첨부의 내용을 검색합니다. From, To, Subject, Received, Sent 열의 너비를 조절할 수 있습니다. 행을 클릭하거나 방향키로 선택하고 Enter를 누르면 읽기 창이 열립니다. 첨부파일은 읽기 창에서 저장할 수 있습니다.
- **Windows Explorer 스타일 UI**: 아이콘 툴바, 주소 표시줄/브레드크럼, 즐겨찾기와 드라이브 폴더 트리, 상세/목록/아이콘/타일 보기, 컬럼 폭 조절
- **정렬/표시**: 이름/크기/수정일/유형/만든 날짜/액세스 날짜 정렬, 숨김 파일/확장자 표시 토글
- **테마**: 라이트 테마 기본, 상단 아이콘으로 라이트/다크 전환 및 설정 저장
- **미리보기**: `Space`로 독립 창에서 Quick Look 스타일 미리보기, 로딩 중 상단 진행 표시
  - WAV는 채널별 파형을 표시합니다. X/Y축을 따로 확대·축소하고 좌우 드래그로 시간 구간을 이동합니다. `↑`·`↓`로 다른 파일을 거쳐도 같은 미리보기 창에서는 WAV 축 배율을 유지합니다. 소리는 **재생**을 눌러 시작합니다.
  - 이미지, 텍스트/코드(CP949/EUC-KR 자동 감지), Markdown, PDF, 오디오, 동영상 재생
  - 이미지·PDF·텍스트·Markdown·동영상은 기본 150%로 표시하며 미리보기 창의 − / + 버튼으로 50~300% 조절 (Office 문서는 핸들러에 따라 확대 지원 여부가 다름)
  - Word·Excel·PowerPoint·Visio 문서는 Windows에 등록된 미리보기 핸들러로 자동 표시하고 창 크기에 맞춰 갱신
  - BLF 파일은 백그라운드에서 끝까지 인덱싱하며 CAN 및 CAN FD 프레임의 경과 시간, 채널, ID, 송수신 방향, DLC, 데이터를 표시
  - 텍스트(ASC·BLF 포함) 미리보기에서 **필터 / 검색** 버튼으로 전환합니다. 필터는 일치한 줄만 표시합니다. 검색은 전체 내용을 표시하고 일치한 줄을 강조하며 **이전 일치 / 다음 일치**로 이동할 수 있습니다. 두 모드는 검색어와 줄 표시 형식을 공유합니다.
  - 쉼표로 구분한 검색어를 최대 10개까지 입력할 수 있습니다. Enter 또는 **적용**으로 시작하고 **초기화**로 전체 보기를 복원합니다.
  - BLF에서 `783, 78B`처럼 3자리 표준 CAN ID 또는 8자리 확장 CAN ID를 입력하면 ID 열에서 정확히 일치하는 프레임을 표시. `text:783`으로 입력하면 표시된 줄 전체에서 문자열 검색
  - 문서 미리보기 중에도 텍스트·Binary HEX 방식으로 전환 가능. 핸들러가 없거나 열기에 실패하면 기존 안내 화면 표시
  - 미리보기의 **찾기** 또는 `Ctrl+F`로 현재 파일을 검색합니다. Binary HEX는 **HEX** 바이트열과 대소문자를 구분하는 **ASCII** 검색을 지원하며, 파일 전체에서 일치한 오프셋으로 이동합니다.
  - 자동 모드에서 PDF는 텍스트 레이어의 일치 위치로 이동합니다. Markdown은 원문을, DOCX·XLSX·PPTX는 추출 텍스트를 미리보기 위의 검색 패널에서 표시합니다.
  - 미지원 형식은 텍스트·Binary HEX 방식 또는 연결 프로그램을 선택할 수 있습니다.
- **썸네일**: 아이콘/타일 보기에서 이미지 썸네일 비동기 로드
- **멀티뷰**: 최대 2×2(4패널), `1×1 / 1×2 / 2×2` 레이아웃, 패널 경계 드래그로 크기 조절, 패널별 독립 경로/히스토리/정렬/스크롤
- **탭**: 패널당 최대 100개 탭, 패널별 히스토리 유지
- **다중 선택**: Ctrl/Shift 클릭, Shift+방향키, 전체 선택, 범위 선택
- **셸 통합**: 파일/폴더/빈 영역을 우클릭하면 Windows 전체 셸 컨텍스트 메뉴를 바로 표시
- **빠른 이동**: 3초 이내에 입력한 문자열로 현재 폴더의 파일·폴더 이름 검색, 선택한 폴더에서 `Alt + ↓`로 진입
- **OneDrive 상태**: Status 열에 Windows 탐색기의 원본 동기화·공유 아이콘을 표시합니다. 상태 정보는 백그라운드에서 조회하여 폴더 이동을 지연시키지 않습니다.
- **즐겨찾기·CMD**: 상단의 별 버튼으로 현재 폴더를 즐겨찾기에 추가하고, CMD 버튼으로 현재 패널 폴더에서 명령 프롬프트 실행. 각 패널 아래 한 줄 입력란에서 명령을 입력하고 Enter 또는 실행을 누르면 해당 폴더의 CMD 창에서 실행
- **파일 작업**: 복사/잘라내기/붙여넣기, 휴지통 삭제/영구 삭제, 이름 변경, 새 폴더, 속성, 연결 프로그램, 경로 복사
- **목록 갱신·실행 표시**: 복사·이동 완료 후 자동 갱신하고 목록 클릭 시 외부 변경을 반영합니다. 파일 실행·열기 중에는 회전 커서를 표시하며, F2 이름 변경 시 커서는 파일명 끝에서 시작합니다.
- **드래그 앤 드롭**: Explorer와 파일을 주고받고, 폴더 위로 드롭해 이동/복사
- **다중 창**: 현재 폴더를 새 창으로 열기(별도 프로세스)
- **세션 복원**: 창 크기·최대화 상태, 레이아웃·패널 분할 크기, 테마, 각 패널의 탭·경로·정렬·보기·컬럼 폭·스크롤 복원. 시작 창은 주 모니터 중앙에 배치합니다.
- **한글 지원**: Pretendard 폰트 번들, 한국어 파일명/인코딩 대응

## 파일 암호화 WAV와 녹음 복원

1. 파일 목록에서 최대 10 MiB인 파일 한 개를 선택하고 `Ctrl + E`를 누릅니다. 예상 재생 시간과 WAV 크기를 확인한 뒤 `.wfkey.txt` 저장 위치를 선택합니다. winFinder는 파일마다 새 AES-128-GCM 키를 만들고 원본 폴더에 `winFinder-<전송ID>.wav`를 저장합니다.
2. WAV를 S/PDIF로 재생하고 수신 쪽에서 **48 kHz, 16비트 스테레오 PCM WAV**로 캡처합니다. 재생 전에 캡처를 시작하고 끝까지 유지합니다. 재생과 수신 모두 샘플 값을 그대로 유지하는 설정을 사용하세요. 음량 조절, EQ, 채널 믹싱, 리샘플링은 샘플 값을 바꿉니다.
3. 녹음 WAV 한 개를 선택하고 `Ctrl + D`를 누릅니다. 암호화할 때 생성한 `.wfkey.txt`와 복원 폴더를 선택합니다. 파일 인증에 성공하면 원래 파일명으로 복원합니다. 같은 이름이 있으면 `파일명 (1).확장자`처럼 번호를 붙입니다.

텍스트 키 파일에는 두 자리 16진수 값 16개가 공백으로 구분되어 있습니다. 키 파일은 WAV와 분리해 보관합니다. 새 WAV는 암호문을 PCM 샘플에 직접 담습니다. 오류 정정 데이터는 본문의 약 0.8%이며 블록마다 손상된 스테레오 샘플 프레임 한 개를 정정합니다. 앞뒤 패턴에 약 1.10 MiB가 고정으로 추가됩니다. 원본 1 MiB는 약 2.11 MiB·11.5초, 원본 10 MiB는 약 11.18 MiB·61초입니다. 기존 OFDM 녹음은 기존 키 파일로 복원할 수 있습니다.

외부 녹음 장비는 아래 톤을 순서대로 감지해 전송 구간을 구분할 수 있습니다. 각 톤의 길이는 1초입니다.

| 구간 | 1초 | 2초 | 3초 |
| --- | ---: | ---: | ---: |
| 시작 | 950 Hz | 1450 Hz | 2050 Hz |
| 종료 | 1100 Hz | 1650 Hz | 2300 Hz |

### Python으로 복원

Python 3.12 이상을 사용합니다. [scripts/decode_audio_wav.py](scripts/decode_audio_wav.py), S/PDIF PCM WAV, 키 파일을 복원할 PC로 옮겨 아래 명령을 실행합니다. Python 디코더는 새 텍스트 키와 기존 S/PDIF PCM용 바이너리 키를 읽습니다.

```bash
python3 -m pip install cryptography
python3 decode_audio_wav.py "recording.wav" "source.wfkey.txt" -o "restored"
```

`-o` 옵션은 복원 폴더를 지정합니다. 생략하면 현재 폴더에 저장합니다. 인증에 성공하면 원래 이름으로 복원하고, 같은 이름이 있으면 번호를 붙입니다.

## 검색 사용법

### 검색할 폴더 추가

1. winFinder에서 검색할 폴더로 이동합니다. 여러 패널을 쓰는 경우 등록할 폴더가 열린 패널을 선택합니다.
2. 상단의 **검색 폴더 추가**를 누릅니다. 등록한 폴더와 그 아래의 모든 하위 폴더가 검색 범위에 들어갑니다. 세 검색 창은 왼쪽 **검색 폴더**에 등록된 전체 범위를 사용합니다.
3. 상단에서 **파일 검색**, **문서 내용 검색**, **메일 검색** 중 원하는 창을 열고 검색어를 입력합니다. 파일 검색은 `Ctrl + Shift + F`로도 열 수 있습니다. 결과는 입력과 색인 진행에 따라 갱신됩니다.

왼쪽 **검색 폴더**에서 등록한 폴더로 이동하거나 등록을 해제할 수 있습니다. 상위 폴더를 해제한 뒤에도 별도로 등록해 둔 하위 폴더는 계속 검색할 수 있습니다.

| 검색 창 | 검색 대상 | 사용 예 |
|---|---|---|
| 파일 검색 | 파일명, 폴더명 또는 전체 경로 | `ext:pdf;xlsx 회의록` |
| 문서 내용 검색 | 색인된 문서의 파일명과 추출한 텍스트 | `body:"주간 회의"` |
| 메일 검색 | PST 메일의 보낸 사람, 받는 사람, 제목, 본문, 첨부파일 이름과 지원 형식의 내용 | `attachment:회의록` |

### 파일 검색

검색창 상단에서 **파일명**, **폴더명**, **전체 경로** 중 선택합니다. 기본 모드는 **파일명**입니다. 모드를 바꾸면 입력한 검색어를 그대로 사용해 첫 페이지부터 검색합니다.

**파일명**은 파일 자체의 이름과 확장자를, **폴더명**은 폴더 자체의 이름을 검색합니다. 영문 대소문자 구분 없이 검색하며 한글 초성도 사용할 수 있습니다. 아래는 **전체 경로** 모드에서 파일과 폴더를 검색하는 예입니다.

| 입력 예 | 검색 결과 |
|---|---|
| `광고` | 이름이나 경로에 `광고`가 있는 파일과 폴더 |
| `ㅈㄱㅂㄱ` | `주간보고서.pdf`처럼 이름이나 경로에 해당 초성이 이어지는 항목 |
| `Projects\2026` | 경로에 `Projects\2026`이 포함된 항목 |
| `ext:pdf;xlsx` | PDF 또는 XLSX 파일. 여러 확장자는 세미콜론으로 구분합니다. |
| `ext:pdf;xlsx 회의록` | 이름이나 경로에 `회의록`이 있는 PDF 또는 XLSX 파일 |
| `folder: 회의록` | 이름이나 경로에 `회의록`이 있는 폴더 |
| `file: 회의록` | 이름이나 경로에 `회의록`이 있는 파일 |
| `hello world` | `hello world`, `hello    world`, `helloworld`, `hello_world`처럼 두 단어가 같은 순서로 이어지는 항목 |

`folder:`와 `file:`은 결과의 종류를 제한합니다. 검색어 없이 `folder:`, `file:` 또는 `ext:pdf`만 입력해 해당 종류를 모두 찾을 수 있습니다. OneDrive 온라인 전용 파일도 이름과 경로로 검색할 수 있습니다.

### 문서 내용 검색

지원 형식에서 추출한 텍스트와 색인된 파일명을 검색합니다. `body:`를 붙이면 문서 안의 텍스트로, `title:`을 붙이면 파일명으로 범위를 좁힙니다. 여러 단어를 같은 필드에서 찾으려면 `body:"주간 회의"`처럼 따옴표로 묶거나 각 조건에 `body:`를 붙입니다.

| 입력 예 | 검색 결과 |
|---|---|
| `회의록` | 색인된 파일명이나 문서 내용에 `회의록`이 있는 문서 |
| `body:"주간 회의"` | 문서 안에 `주간 회의` 구절이 있는 문서 |
| `title:보고서 AND body:납기` | 파일명에 `보고서`가 있고 문서 안에 `납기`가 있는 문서 |
| `body:납기 OR body:일정` | 문서 안에 `납기` 또는 `일정`이 있는 문서 |
| `body:납기 -title:초안` | 문서 안에 `납기`가 있고 파일명에 `초안`이 들어간 문서를 제외한 결과 |

일반 단어를 공백으로 이어 입력하면 순서대로 인접한 구절을 찾습니다. 예를 들어 `hello world`는 `hello world`, `helloworld`, `hello_world`를 찾습니다. 떨어진 단어를 각각 찾는 조건은 `hello AND world`, 둘 중 하나를 찾는 조건은 `hello OR world`로 입력합니다.

| 지원 형식 | 추출 범위 |
|---|---|
| `TXT`, `MD`, `LOG`, `CSV`, `TSV`, `JSON`, `XML`, `INI`, `CFG`, `YAML`, `YML`, `TOML`, `RST` | 텍스트 |
| `HTML`, `HTM` | 페이지에서 추출한 텍스트 |
| `DOCX` | 본문, 머리글·바닥글, 각주·미주 |
| `XLSX` | 시트 이름과 셀 값 |
| `PPTX` | 슬라이드와 발표자 노트의 텍스트 |
| `PDF` | 페이지 텍스트. Windows 배포 빌드는 텍스트가 부족한 페이지에 한·영 OCR도 적용합니다. |

문서 파일은 최대 256 MiB, 추출 텍스트는 최대 64 MiB까지 처리합니다. OneDrive 온라인 전용 문서는 로컬에서 사용할 수 있게 된 뒤 색인합니다. 스캔 PDF는 색인에 더 오래 걸릴 수 있으며, 검색 창에서 **OCR 일시정지**와 **OCR 재개**를 선택할 수 있습니다.

### 메일 검색

등록한 폴더와 하위 폴더에 저장된 PST 파일을 색인합니다. 검색 필드를 지정하지 않으면 보낸 사람, 받는 사람, 제목, 본문, 첨부파일을 함께 검색합니다. 문서 내용 검색과 같은 구절 문법 및 `AND`·`OR`를 사용할 수 있습니다.

| 입력 예 | 검색 결과 |
|---|---|
| `회의록` | 메일의 검색 필드나 첨부파일에서 `회의록`을 찾은 결과 |
| `from:홍길동` | 보낸 사람에서 `홍길동`을 찾은 메일 |
| `to:홍길동` | 받는 사람에서 `홍길동`을 찾은 메일 |
| `subject:"주간 회의"` | 제목에 `주간 회의` 구절이 있는 메일 |
| `body:납기` | 메일 본문에 `납기`가 있는 메일 |
| `attachment:회의록` | 첨부파일 이름이나 지원 형식의 첨부 내용에 `회의록`이 있는 메일 |
| `from:홍길동 AND subject:회의` | 홍길동이 보냈고 제목에 `회의`가 있는 메일 |

첨부 내용은 DOCX, XLSX, PPTX, PDF 형식에서 추출합니다. 첨부파일마다 최대 256 MiB까지 내용 추출을 시도하며, 이름을 읽을 수 있으면 다른 형식의 첨부 이름도 검색할 수 있습니다. 여러 첨부에서 일치해도 결과에는 메일 한 통으로 표시됩니다. 메일 본문과 각 첨부파일은 각각 색인하므로 `AND`로 묶은 조건은 같은 색인 항목에서 함께 일치해야 합니다.

결과에는 **From**, **To**, **Subject**, **Received**, **Sent** 열이 표시됩니다. 기본 순서는 수신 시간이 최신인 메일부터이며, 수신 시간이 없는 메일에는 발신 시간을 사용합니다. 행을 클릭하거나 `↑`·`↓`로 선택한 뒤 `Enter`를 누르면 메일이 열립니다. 읽기 창에서 첨부파일 옆의 **저장** 버튼으로 첨부를 저장할 수 있습니다.

읽기 창에서는 제목, 보낸 사람, 받는 사람, 본문과 첨부파일 이름에서 일치한 부분을 노란색으로 표시합니다. **일치 구절 보기** 버튼이 표시되면 검색어가 있는 구절을 앞뒤 문맥과 함께 볼 수 있습니다. **첨부파일 내부에서만 일치한 경우에도 메일은 검색 결과에 표시됩니다.** 이 경우 읽기 창에는 검색어가 보이지 않을 수 있습니다. `attachment:키워드`로 첨부에서 찾은 결과를 확인하거나, 첨부를 저장해 문서에서 해당 구절을 찾을 수 있습니다.

메일 창의 `메일 색인 중`과 PST·메일 집계로 진행 상태를 확인할 수 있습니다. 색인된 메일부터 검색 결과에 나타납니다. `잠금 해제 대기`가 표시되면 PST를 쓰기용으로 열어 둔 Outlook을 닫거나 해당 PST를 해제하면 winFinder가 다시 읽기를 시도합니다. 앱을 다시 실행하면 저장한 색인 진행 지점부터 이어갑니다.

### 결과 열기와 결과가 적을 때 확인할 항목

- 파일 검색과 문서 내용 검색은 열 제목을 눌러 결과를 정렬할 수 있습니다. 결과 행을 더블클릭하면 파일을 기본 앱에서 열거나 폴더로 이동합니다. `↑`·`↓`로 결과를 선택하고 `Space`를 누르면 파일을 미리볼 수 있습니다. 오른쪽 폴더 아이콘은 항목의 폴더 경로를 복사합니다.
- 세 검색 창에서 열 경계를 끌어 너비를 조절할 수 있습니다. 한 페이지에는 최대 2,000개가 표시됩니다. `이전`과 `다음`으로 페이지를 이동합니다.
- 결과가 적으면 왼쪽 **검색 폴더**와 검색 창의 `폴더 읽는 중`, `본문 색인 중`, `메일 색인 중`, `건너뜀` 표시를 확인하세요. 파일명이나 경로로 먼저 검색하면 대상 파일이 등록 범위에 있는지 확인할 수 있습니다.
- 파일 이름은 검색되는데 본문 결과가 없으면 문서 형식, OneDrive 로컬 사용 가능 여부, 스캔 PDF의 OCR 상태를 확인하세요. 접근이 거부되거나 잠겨 건너뛴 경로의 로그 위치는 [상태 저장 위치](#상태-저장-위치)에 나와 있습니다.

## 단축키

상단의 **단축키** 메뉴에서도 전체 목록을 볼 수 있습니다.

| 키 | 동작 |
|---|---|
| `Space` | 파일 미리보기 열기/닫기, 폴더 속성 열기 |
| 미리보기에서 `↑` / `↓` | 미리보기를 연 목록에서 이전/다음 파일 선택 및 표시 |
| `Esc` | 미리보기/주소 편집 닫기 |
| `↑` / `↓` | 선택 이동 |
| 문자 입력 | 3초 이내 연속 입력한 문자열로 이름 찾기 |
| `Shift + ↑` / `↓` | 선택 범위 확장 |
| `Enter` | 선택한 폴더/파일 열기 |
| `F2` | 이름 변경 |
| `Alt + ←` / `→` | 뒤로 / 앞으로 |
| `Alt + ↑` / `Backspace` | 상위 폴더로 이동 |
| `Alt + ↓` | 선택한 폴더 안으로 이동 |
| `Alt + Enter` | 속성 |
| `Ctrl + O` | 선택 항목 열기 |
| `Ctrl + T` / `W` | 새 탭 / 탭 닫기. 마우스를 탭에 2초간 올려 두면 `×`로도 닫을 수 있습니다. |
| `Ctrl + Tab` / `Ctrl + Shift + Tab` | 다음 / 이전 탭 |
| `Ctrl + ←` / `Ctrl + →` | 활성 패널의 이전 / 다음 탭 |
| `Ctrl + 1..4` | 패널 포커스 이동 |
| `Ctrl + N` / `Ctrl + Shift + N` | 새 폴더 |
| `Ctrl + L` / `Alt + D` | 주소 표시줄 편집 |
| `F5` | 새로 고침 |
| `Ctrl + A` | 전체 선택 |
| `Ctrl + C` / `X` / `V` | 복사 / 잘라내기 / 붙여넣기 |
| `Delete` | 휴지통으로 삭제 |
| `Shift + Delete` | 영구 삭제 |

Windows에서는 `Command` 대신 `Ctrl`을 사용합니다.

## 개발 환경

- Rust stable (2024 edition)
- macOS 및 Windows에서 개발/실행 가능 (Windows 전용 셸 기능은 `#[cfg(windows)]`로 격리)

```bash
cargo run -p winfinder-app
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

## Windows에서 직접 빌드하기

GitHub에서 소스를 내려받아 Windows PC에서 직접 `winFinder.exe`를 빌드할 수 있습니다.

### 1. 필수 도구 설치

PowerShell을 열고 다음 명령으로 Git, Rust, Visual Studio Build Tools를 설치합니다.

```powershell
winget install --id Git.Git -e
winget install --id Rustlang.Rustup -e
winget install --id Microsoft.VisualStudio.2022.BuildTools -e --override "--wait --passive --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
```

설치 후 PowerShell을 새로 열고 Rust MSVC 툴체인을 설정합니다. 기존 터미널에서 `cargo`를 찾지 못하면 새 터미널을 열거나 `$env:USERPROFILE\.cargo\bin\cargo.exe`를 사용하세요.

```powershell
rustup toolchain install stable-x86_64-pc-windows-msvc
rustup default stable-x86_64-pc-windows-msvc
rustc -V
cargo -V
```

- Visual Studio Build Tools에는 **Desktop development with C++**와 Windows 10/11 SDK가 포함되어야 합니다.
- Visual Studio가 이미 설치되어 있다면 C++ 데스크톱 개발 워크로드만 추가해도 됩니다.
- `winget`을 사용할 수 없다면 Git, Rust, Visual Studio Build Tools를 각각 공식 사이트에서 설치하세요.

### 2. 소스 다운로드

Git으로 내려받는 경우:

```powershell
git clone https://github.com/youngtaek-Leem/winFinder.git
cd winFinder
```

Git 없이 내려받는 경우 [GitHub 저장소](https://github.com/youngtaek-Leem/winFinder)에서 **Code → Download ZIP**을 선택하고 압축을 푼 뒤 해당 폴더로 이동합니다.

```powershell
cd C:\path\to\winFinder
```

### 3. 빌드

```powershell
./scripts/prepare-search-native.ps1
cargo build -p winfinder-app --release --locked --features portable-windows
```

결과물은 `target\release\winFinder.exe`입니다. 처음 빌드는 의존성 컴파일 때문에 몇 분 걸릴 수 있습니다.

디버그 빌드:

```powershell
cargo build -p winfinder-app
.\target\debug\winFinder.exe
```

### 4. PDF 미리보기용 PDFium 준비(선택)

Windows 배포 빌드에는 PDFium과 한·영 OCR 모델이 포함됩니다. `portable-windows` 기능을 끈 개발 빌드의 PDF 미리보기는 실행 파일과 같은 폴더에 `pdfium.dll`이 필요합니다.

```powershell
Invoke-WebRequest -Uri "https://github.com/bblanchon/pdfium-binaries/releases/download/chromium%2F8152/pdfium-win-x64.tgz" -OutFile "pdfium-win-x64.tgz"
tar -xzf "pdfium-win-x64.tgz"
Copy-Item ".\bin\pdfium.dll" ".\target\release\"
```

디버그 빌드에서 사용하려면 `target\debug\`에 복사하세요. 외부에 배포할 때는 압축을 푼 폴더의 `LICENSE`와 `licenses` 폴더도 함께 포함하세요.

### 5. 실행

```powershell
.\target\release\winFinder.exe
```

또는 다음 명령으로 빌드와 실행을 한 번에 할 수 있습니다.

```powershell
cargo run -p winfinder-app --release
```

### 문제 해결

- `link.exe not found` 또는 MSVC 링커 오류: Visual Studio Build Tools의 C++ 워크로드와 Windows SDK를 설치한 뒤 PowerShell을 다시 여세요. 필요하면 **Developer PowerShell for VS 2022**에서 빌드하세요.
- PDF가 미리보기로 열리지 않음: `pdfium.dll`이 `winFinder.exe`와 같은 폴더에 있는지 확인하세요.
- 화면이 표시되지 않거나 GPU 오류가 발생함: Windows 기본 렌더러는 WGPU(DirectX 12)입니다. 다음처럼 Glow 렌더러로 실행해 볼 수 있습니다.

```powershell
$env:WINFINDER_RENDERER = "glow"
.\target\release\winFinder.exe
```

- Visual C++ 재배포 패키지는 필요하지 않습니다. 릴리스 빌드는 정적 CRT로 링크됩니다.

## macOS에서 Windows x64 크로스 빌드

GitHub Actions의 macOS 러너에서 `cargo-xwin`으로 `x86_64-pc-windows-msvc` 대상 크로스 컴파일합니다.

```bash
rustup target add x86_64-pc-windows-msvc
cargo install cargo-xwin --locked
cargo xwin build -p winfinder-app --release --target x86_64-pc-windows-msvc
```

결과물: `target/x86_64-pc-windows-msvc/release/winFinder.exe`

## 릴리스

최신 다운로드: <https://github.com/youngtaek-Leem/winFinder/releases/latest>

`v*` 태그를 push하면 `.github/workflows/build-windows.yml`이 실행되어 다음을 GitHub Release에 첨부합니다.

- `winFinder-<version>-windows-x64.zip` (단일 실행 파일과 문서·라이선스)
- `SHA256SUMS.txt`

수동 실행(`workflow_dispatch`)은 빌드 아티팩트만 업로드합니다.

## 상태 저장 위치

- Windows: `%APPDATA%\winFinder\state.json`
- 검색 색인: `%LOCALAPPDATA%\winFinder\search`
- 메일 전용 색인은 `mail-v1`, 진행 상태 DB는 `mail-v1.sqlite`에 저장됩니다. Outlook에서 PST를 쓰기용으로 열어 둔 동안은 잠금 해제를 기다립니다. 색인한 묶음부터 검색에 표시되고, 앱을 다시 실행하면 저장한 진행 지점부터 이어갑니다.
- 검색 색인 중 접근이 거부되거나 잠겨 건너뛴 경로: `%LOCALAPPDATA%\winFinder\search\access-denied.jsonl`
- macOS(개발): `~/Library/Application Support/winFinder/state.json`

## 미리보기 의존성

- 등록 폴더는 하위 폴더까지 감시합니다. 상위 폴더를 해제해도 별도로 등록한 하위 폴더는 검색할 수 있습니다. OneDrive 온라인 전용 파일은 이름·경로 검색에 포함되며 본문 색인은 로컬에서 사용 가능해진 뒤 처리합니다.
- 시작 시 등록 범위를 확인하고, 이후에는 Windows의 파일·폴더 변경 알림으로 색인을 갱신합니다.
- Windows 배포 빌드에서 스캔 PDF의 한·영 OCR은 오프라인으로 동작합니다. 문서 내용 검색 창에서 OCR을 일시정지하거나 재개할 수 있습니다.
- 오디오는 `rodio`로 재생합니다.
- 동영상은 Windows Media Foundation으로 재생합니다. 오디오 트랙은 최대 128MB PCM까지 미리 디코딩하며, 이를 넘는 긴 영상은 무음으로 재생됩니다.

## 실행 문제 해결

- 다운로드한 zip 파일의 속성에서 **차단 해제(Unblock)** 를 선택한 뒤 압축을 완전히 풀어 주세요.
- Windows SmartScreen이 표시되면 **추가 정보 → 실행** 을 선택하세요.
- v0.1.2부터 Visual C++ 재배포 패키지가 필요 없도록 정적 CRT로 빌드합니다.
- 실행 중 오류 창이 표시되면 `%APPDATA%\winFinder\startup-error.log` 또는 `crash.log` 내용을 확인해 주세요.
- v0.1.3부터 Windows에서는 OpenGL 대신 **WGPU(DirectX 12)** 렌더러를 기본으로 사용합니다. DirectX 12 하드웨어 가속이 없으면 Windows의 WARP 소프트웨어 렌더러로 실행됩니다.
- UTM 같은 가상 머신에서 화면이 표시되지 않으면 게스트의 DirectX/GPU 드라이버(UTM의 실험적 DirectX 지원 등)를 확인하세요.
- 렌더러를 강제로 바꾸려면 실행 전에 환경 변수를 지정합니다.
  - PowerShell: `$env:WINFINDER_RENDERER="glow"; .\winFinder.exe` (또는 `"wgpu"`)
  - 명령 프롬프트: `set WINFINDER_RENDERER=glow` 후 `winFinder.exe`
  - macOS 개발 빌드는 기본이 OpenGL(`glow`)이며, `WINFINDER_RENDERER=wgpu`로 WGPU를 사용할 수 있습니다.

## 라이선스

MIT. 번들 폰트 및 PDFium 라이선스는 `THIRD_PARTY_NOTICES.md`를 참고하세요.

## Codex 문서·메일 질의응답 (MCP)

로컬 `winfinder-mcp.exe`를 Codex에 등록하면 기존 검색 폴더의 문서·PST 메일·첨부파일을 읽기 전용으로 검색하고 출처 구간을 읽을 수 있습니다. winFinder 종료 중에는 마지막 색인을 사용합니다. [설치·사용법·접근 범위와 제한](docs/CODEX_RESEARCH.md)을 참고하세요.
