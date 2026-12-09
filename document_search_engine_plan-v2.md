# Windows 로컬 파일·문서·이메일(PST) 통합 고속 검색 엔진 개발 계획서 (v2)

## 1. 프로젝트 개요
* **목적**: 사용자가 지정한 로컬 업무 폴더 내의 **모든 파일명·경로(Everything급 즉시 검색)**와 **문서(MS Office, PDF/OCR) 및 대용량 Outlook 이메일(`.pst`) 본문**을 통합 색인·검색·열람하는 초경량 Windows 데스크톱 애플리케이션 개발
* **타겟 플랫폼**: Windows 10 / 11 (x86_64) 전용
* **개발 언어**: Rust (단일 정적 바이너리 배포, 메모리 안전성 및 SIMD/멀티스레드 고속 처리)
* **운영 환경 제약**: 사내 업무용 PC 환경 (CrowdStrike 등 EDR 보안 솔루션 상시 구동, 일반 사용자 권한(Non-Admin) 실행)

---

## 2. 핵심 요구사항 정의

### 2.1 기능적 요구사항 (Functional Requirements)
1. **검색 범위 관리 (선택 폴더 한정)**
   * 사용자가 설정한 특정 루트 폴더 목록(예: `D:\업무자료`, `C:\Users\사용자\Documents`, `E:\MailArchive` 등)으로만 스캔 및 실시간 감시 범위 한정
   * 폴더 추가/제거 시 파일명 인덱스 및 본문 색인 큐에 즉시 반영
2. **Everything급 초고속 파일명·경로 검색 (Instant File Search)**
   * 타이핑과 동시에(키 입력당 **10ms 이내**) 파일명 및 경로 부분 문자열 매칭 결과 즉시 출력
   * **한글 초성 검색** 지원 (예: `ㅈㄱㅂㄱ` 입력 시 `주간보고서_2026.docx` 즉시 매칭)
   * Everything 호환 핵심 필터 문법 지원 (`ext:pdf;xlsx`, `folder:`, `file:`, 다중 키워드 AND 검색)
   * Windows 네이티브 폴더 감시(`ReadDirectoryChangesW`)를 통한 파일 생성·삭제·이름 변경 실시간 인덱스 동기화
3. **문서 및 이메일 본문 심층 검색 (Deep Content Search)**
   * **MS Office**: `.docx`, `.xlsx`, `.pptx` 본문, 표, 슬라이드 텍스트 추출
   * **PDF (일반 및 스캔 문서)**: 텍스트 레이어 직접 추출 및 텍스트 부재 페이지 자동 판별 후 **내장 오프라인 OCR** 수행
   * **Outlook 아카이브 이메일 (`.pst`)**: 약 3GB 규모 단일 `.pst` 파일의 폴더 트리 순회, 메일 헤더·본문(CP949/UTF-8, HTML/RTF 정제) 스트리밍 추출 및 메일 내 첨부파일(Office/PDF) 재귀 색인
4. **가볍고 빠른 즉석(On-the-fly) 열람 뷰어**
   * 일반 파일 더블클릭 시 Windows 기본 앱 실행 또는 우측 미리보기 패널에서 텍스트 즉시 확인
   * `.pst` 이메일 검색 결과 선택 시 임시 파일(`.eml`) 디스크 생성 없이 `Node ID` 오프셋 직접 조회로 본문 및 첨부파일 목록 즉시 렌더링

### 2.2 비기능적 및 보안(EDR) 요구사항 (Non-Functional & Security Requirements)
1. **CrowdStrike, Microsoft Defender 등 사내 보안 솔루션(EDR) 오탐 방지**
   * **로우 레벨 드라이브 접근 배제**: 관리자 권한이 필요하고 랜섬웨어/디스크 덤프로 오탐되는 NTFS MFT(`\\.\C:`) 직접 읽기 배제, 허용된 폴더에 대한 표준 Win32 API만 사용
   * **In-Process 처리**: Tesseract, Poppler, LibreOffice 등 외부 `.exe` 자식 프로세스 호출 전면 금지
   * **정적 링크(Static Linking)**: 외부 `.dll` 동적 로딩 최소화, 순수 Rust 크레이트 및 정적 빌드 적용
   * **디스크 쓰기 및 I/O 스로틀링**: 임시 파일 생성 금지, 본문 파싱 워커 스레드 수 제한(2~4개) 및 미세 지연 적용으로 대량 파일 변조 오탐 방지
2. **성능 및 리소스 최적화**
   * **이중 엔진 분리 아키텍처**: 0~10ms 응답을 보장하는 `인메모리 파일명 엔진`과 대용량 본문을 처리하는 `Tantivy 전문 검색 엔진`을 분리하여 UI 블로킹 원천 차단
   * **Zero-Copy 즉시 구동**: 종료 시 인메모리 파일명 트리를 `rkyv` 포맷으로 저장하고 재실행 시 `memmap2`로 매핑하여 0.05초 이내 부팅 완료
   * **인덱스 용량 경량화**: `tantivy`에는 본문 원문을 저장(`STORED`)하지 않고 색인(`INDEXED`)만 수행하여 디스크 점유율을 원본의 10~15% 수준으로 억제

---

## 3. 시스템 아키텍처 및 Windows 특화 기술 스택

### 3.1 이중 검색 엔진 통합 아키텍처
```text
[사용자 선택 폴더 목록 (Watched Folders)]
       │
       ├─── (1) 파일 시스템 메타데이터 계층 (Everything급 속도) ──────────────────────┐
       │      ├─ 초기 고속 수집: Win32 FindFirstFileExW (jwalk / ignore)              │
       │      ├─ 실시간 감시: Win32 ReadDirectoryChangesW (notify)                    │
       │      └─ 인메모리 인덱스: Flat Arena + 초성 버퍼 (rkyv + memmap2 + memchr)    │
       │                                                                              ▼
       │                                                                    [통합 검색 UI (egui)]
       │                                                                    ├─ 상단: 파일명 즉시 결과 (5ms)
       └─── (2) 문서·이메일 본문 심층 색인 계층 (Tantivy) ──────────────────▶ └─ 하단: 본문/이메일 결과 (50ms)
              ├─ MS Office 파서 (zip + quick-xml / calamine)                          ▲
              ├─ PDF 파서 (lopdf) ──(스캔본)──▶ 내장 OCR (pdfium-render + ocrs)       │
              └─ 3GB .pst 스트리밍 파서 (outlook-pst) ──(첨부파일 재귀)───────────────┘
```

### 3.2 핵심 Rust 크레이트(Crate) 구성
| 구분 | 선정 크레이트 | 역할 및 Windows 최적화 포인트 |
| :--- | :--- | :--- |
| **Windows API 바인딩** | `windows` (Microsoft 공식) | `FILE_SHARE_READ \| FILE_SHARE_WRITE` 공유 읽기 및 프로세스 우선순위 제어 |
| **고속 디렉토리 스캔** | `jwalk` / `ignore` | Win32 `FindFirstFileExW` 기반 병렬 디렉토리 고속 열거 |
| **실시간 폴더 감시** | `notify` | Windows `ReadDirectoryChangesW` 커널 이벤트 비동기 수신 |
| **Zero-Copy 직렬화** | `rkyv`, `memmap2` | 인메모리 파일 트리의 무파싱(Zero-Copy) 디스크 저장 및 즉시 로딩 |
| **초고속 문자열 매칭** | `memchr` | SIMD 가속 기반 부분 문자열(`memmem`) 병렬 고속 검색 |
| **전문 검색 엔진** | `tantivy` | 문서 및 이메일 본문 고속 역색인(Inverted Index) 및 스니펫 추출 |
| **한국어 형태소 분석** | `lindera` (ko-dic) | 사전 내장형 순수 Rust 한국어 토크나이저 |
| **PST 이메일 파싱** | `outlook-pst` | Microsoft 공식 순수 Rust `.pst` 바이너리 스트리밍 파서 |
| **Office 및 PDF/OCR** | `zip`, `quick-xml`, `calamine`, `lopdf`, `pdfium-render`, `ocrs` | 외부 실행 파일 없는 순수 In-Process 문서 텍스트 및 OCR 추출 |
| **인코딩/HTML 정제** | `encoding_rs`, `html2text` | 구형 한국어 이메일(CP949/EUC-KR) 복원 및 HTML 본문 텍스트화 |
| **네이티브 GUI** | `eframe` (`egui`) | WebView2 등 외부 런타임 의존성 없는 단일 `.exe` 초경량 네이티브 UI |

---

## 4. 단계별 상세 개발 계획 (Roadmap)

### Phase 1: Everything급 인메모리 파일명 검색 엔진 구축 (1.5주)
* **목표**: 선택된 폴더 내 수십만 개 파일을 1~2초 내 스캔하고 10ms 이내에 파일명·초성·필터 검색이 가능한 코어 모듈 완성
* **상세 작업**:
  1. Cargo 워크스페이스 구성 (`file-index`, `content-index`, `parsers`, `app-ui` 크레이트 분리)
  2. **Flat Arena 메모리 구조 설계**: 폴더 노드 테이블과 파일 엔트리 배열(`ParentId`, `NameOffset`, `Size`, `ModifiedTime`, `LowerName`, `ChosungName`) 구현
  3. **한글 초성 추출기 구현**: 한글 음절(가~힣)을 초성(`ㄱ`~`ㅎ`)으로 변환해 별도 버퍼에 저장하여 초성 검색 지원
  4. `jwalk` 기반 초기 스캔 및 `notify`(`ReadDirectoryChangesW`) 기반 실시간 생성/수정/삭제/이름변경 이벤트 핸들러 구현
  5. `memchr::memmem` + `rayon` 병렬 검색기 및 검색어 파서(다중 키워드 AND, `ext:`, `folder:`, `file:`) 구현
  6. `rkyv` + `memmap2` 기반 인덱스 스냅샷 저장 및 0.05초 즉시 로드 검증

### Phase 2: 본문 검색 엔진(`tantivy`) 및 MS Office 파서 통합 (1.5주)
* **목표**: 선택 폴더 내 일반 텍스트 및 MS Office 문서의 증분 본문 색인 파이프라인 구축
* **상세 작업**:
  1. `tantivy` 스키마 정의 (URI/경로, 문서유형, 제목, 발신자, 수정일, 본문 필드) 및 `lindera` 한국어 분석기 연동
  2. `rusqlite` 기반 색인 상태 추적 DB 구축 (파일의 `mtime`과 `size` 비교를 통해 변경된 파일만 본문 재색인)
  3. `zip` + `quick-xml` 및 `calamine` 기반 `.docx`, `.xlsx`, `.pptx` 고속 텍스트 추출기 구현
  4. CrowdStrike 오탐 방지를 위한 워커 스레드 제한(2~4개) 및 I/O 스로틀링(Throttling) 적용

### Phase 3: 3GB `.pst` 이메일 스트리밍 파서 및 재귀 색인 구현 (2주)
* **목표**: 선택 폴더 내에 위치한 대용량 `.pst` 파일의 메모리 안전 스트리밍 색인 및 첨부파일 연동
* **상세 작업**:
  1. Windows 공유 읽기 플래그(`FILE_SHARE_READ | FILE_SHARE_WRITE`)를 적용해 사내 Outlook 실행 중에도 `.pst` 파일 안전 오픈 처리
  2. `outlook-pst` 기반 폴더 트리 순회 및 메일 1건 단위 스트리밍 파싱 파이프라인 구현 (메모리 상한 유지)
  3. `encoding_rs`(CP949/UTF-8) 및 `html2text`를 결합한 메일 본문 텍스트 정제기 구현
  4. 가상 URI 체계(`pst://<PST경로>#<NodeID>`) 적용 및 메일 첨부파일 바이트 스트림(`Vec<u8>`)의 Office/PDF 파서 재귀 호출 연결

### Phase 4: PDF 텍스트 추출 및 내장 오프라인 OCR 파이프라인 (2주)
* **목표**: 일반 PDF 및 스캔 이미지 PDF의 자동 판별 및 백그라운드 OCR 색인
* **상세 작업**:
  1. `lopdf` 기반 PDF 페이지별 텍스트 레이어 추출 및 유효 문자 수 임계치(예: 20자 미만) 기반 스캔 페이지 자동 판별 로직 구현
  2. `pdfium-render` 비트맵 렌더링 + 순수 Rust OCR 엔진(`ocrs`) 연동
  3. OCR 가중치 모델 파일을 `include_bytes!` 매크로로 바이너리에 정적 내장하여 외부 파일 의존성 제거
  4. PC 체감 성능 보호를 위해 OCR 전용 워커 스레드를 1~2개로 격리하고 스레드 우선순위를 `THREAD_PRIORITY_BELOW_NORMAL`로 설정

### Phase 5: Windows 네이티브 UI 및 즉석(On-the-fly) 뷰어 완성 (1.5주)
* **목표**: Everything의 직관성과 본문/이메일 즉석 미리보기를 결합한 단일 실행 파일 완성
* **상세 작업**:
  1. `eframe`(`egui`) 기반 UI 구현: 상단 통합 검색창(키 입력 즉시 반응), 폴더 관리 다이얼로그, 결과 리스트(파일명 매칭 / 본문 매칭 구분), 우측 미리보기 패널
  2. Windows 시스템 한글 폰트(`C:\Windows\Fonts\malgun.ttf`) 로드 및 UI 렌더링 최적화
  3. **즉석 뷰어(Zero-Disk Write)**:
     * 일반 문서 선택 시 추출된 텍스트 스니펫 및 매칭 키워드 하이라이트 표시, 더블클릭 시 Windows 기본 연결 프로그램 실행(`ShellExecuteW`)
     * `.pst` 이메일 선택 시 `NodeID`로 원본 `.pst`에 즉시 접근하여 메일 헤더·본문·첨부파일 목록 표시 및 첨부파일 선택 저장 기능 제공
  4. Windows 트레이 아이콘(System Tray) 상주 및 단축키(예: `Alt + Space` 또는 `Ctrl + Shift + F`)로 즉시 호출 기능 추가

### Phase 6: CrowdStrike 실전 보안 검증 및 배포 패키징 (1주)
* **목표**: 사내 Windows PC 실환경 테스트, 보안 경고 제로화 및 단일 `.exe` 배포
* **상세 작업**:
  1. Release 빌드 최적화 (`Cargo.toml` 내 `lto = true`, `codegen-units = 1`, `strip = true`, Windows 서브시스템 설정으로 콘솔창 숨김 `#![windows_subsystem = "windows"]`)
  2. CrowdStrike 구동 PC에서 수십만 개 파일 스캔, 실시간 변경 감지, 3GB `.pst` 색인, 대량 OCR 수행 시 차단·경고 발생 여부 및 CPU/RAM 점유율 최종 점검
  3. 사내 인증서 코드 서명(Code Signing) 적용 및 최종 단일 실행 파일 배포

---

## 5. 주요 리스크 및 대응 방안

| 리스크 항목 | 발생 가능 원인 | 대응 방안 |
| :--- | :--- | :--- |
| **CrowdStrike 보안 탐지/차단** | 대량 파일 고속 읽기, 외부 `.exe` 실행, 미서명 바이너리 | 로우 레벨 MFT 접근 배제, 외부 프로세스 호출 금지, I/O 스로틀링 적용, 사내 코드 서명 |
| **선택 폴더 내 경로 길이 초과 (`MAX_PATH`)** | Windows 260자 경로 제한으로 깊은 하위 폴더 스캔 실패 | 모든 파일 경로 처리 시 Windows Extended-Length Path 접두사(`\\?\`) 자동 적용 |
| **Outlook 사용 중 `.pst` 잠금 충돌** | Outlook 클라이언트가 해당 `.pst`를 열어둔 상태에서 색인 시도 | `FILE_SHARE_READ \| FILE_SHARE_WRITE` 플래그로 읽기 전용 오픈, 접근 거부 시 재시도 큐 이관 |
| **OCR 구동 시 사내 PC 버벅임** | 스캔 PDF 다수 발견 시 CPU 점유율 급상승 | OCR 전용 저우선순위(`BELOW_NORMAL`) 스레드 풀 분리 및 사용자 활동 중 일시정지 옵션 제공 |
