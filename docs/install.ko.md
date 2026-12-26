# Ubuntu에 VMOtter 설치하기

[English](install.md) · [한국어](install.ko.md)

Ubuntu 24.04 amd64 KVM 워커와 Ubuntu 컨트롤러를 기준으로 설명한다. 한 대에서 두 역할을 겸해도 된다. sudo를 사용할 수 있는 일반 계정으로 진행한다. 빌드 명령은 저장소 루트에서 실행한다. 워커에는 SSH로 접속할 계정이 있고, 컨트롤러에는 새 데이터베이스를 만드는 상황을 가정한다.

## 1. 대상 환경에서 빌드

[안정 버전 Rust와 Cargo](https://rustup.rs/), C 빌드 도구를 준비한다. 웹 대시보드를 빌드할 때는 npm이 포함된 [Node.js](https://nodejs.org/en/download) 22.12 이상인 22.x 또는 그보다 최신 LTS를 사용한다. CLI만 쓰면 npm 명령은 생략한다.

```sh
sudo apt update
sudo apt install build-essential pkg-config
cargo build --locked
target/debug/vmotter --help

npm --prefix apps/dashboard ci
npm --prefix apps/dashboard run build
```

결과물은 `target/debug/vmotter`와 `apps/dashboard/dist/`다. 최적화 빌드는 `cargo build --release --locked`로 만들고 이후 경로를 `target/release`로 바꾼다. 각 워커에 설치 스크립트와 호환되는 Linux 바이너리를 복사한다. 한 서버에서 설치할 때는 저장소 루트에서 `sudo bash scripts/install-worker.sh target/debug/vmotter`를 실행하고 2단계의 원격 설치 명령을 건너뛴다.

## 2. KVM 워커 준비

빌드한 서버에서 워커 SSH 계정을 지정해 실행한다. 시스템 libvirt 권한으로 호스트를 폭넓게 제어할 수 있으므로 신뢰할 수 있는 계정을 쓴다. [Ubuntu libvirt 안내](https://ubuntu.com/server/docs/how-to/virtualisation/libvirt/)도 참고한다.

```sh
scp target/debug/vmotter scripts/install-worker.sh vmotter@worker-01:~/
ssh -t vmotter@worker-01 'sudo bash ~/install-worker.sh ~/vmotter'
```

설치 스크립트는 Ubuntu의 `prometheus-node-exporter`를 기본으로 설치하고 로컬에서만 수신하도록 설정한다. 9100번 포트에서 기존 exporter가 정상 응답하면 그대로 사용한다. 워커에서 `curl -fsS http://127.0.0.1:9100/metrics`로 확인한다. 관리망 수집이 필요하면 `sudo` 다음에 실제 컨트롤러 주소를 넣어 `VMOTTER_METRICS_CONTROLLER=192.168.1.10`을 지정한다. 컨트롤러로 연결되는 사설 인터페이스에 바인딩하고 systemd로 접근을 제한한다. 9100번 포트는 인터넷에 공개하지 않는다. 자동 관리를 끄려면 `sudo` 다음에 `VMOTTER_NODE_EXPORTER=0`을 지정한다. 기존 외부 설치의 접근 정책은 유지된다. exporter 설치만으로 대시보드 이력이 활성화되지는 않는다.

그룹 변경을 반영하려면 워커에 새 SSH 세션으로 접속한다. 하드웨어 가상화와 시스템 libvirt를 확인한다. 예제는 활성 상태인 `default` 네트워크를 사용한다. 목록에 있지만 비활성이라면 `virsh -c qemu:///system net-start default`로 시작한다. 다른 활성 네트워크를 쓰면 아래 명령과 설정의 이름을 함께 바꾼다.

```sh
ls -l /dev/kvm
virsh -c qemu:///system list --all
virsh -c qemu:///system net-list --all
vmotter capacity
vmotter instances
```

## 3. 워커에 원본 이미지 준비

검증한 qcow2 이미지를 사용한다. 아래 예제는 [Ubuntu 24.04 클라우드 이미지](https://cloud-images.ubuntu.com/noble/current/)를 내려받아 공개된 SHA-256 목록과 대조한다. 출처까지 검증하려면 신뢰하는 Ubuntu 서명 키로 목록의 서명도 확인한다. 새 워커에서 한 번 실행한다. **사용 중인 원본 이미지는 삭제하거나 덮어쓰지 않는다.** 새 버전은 다른 경로와 이미지 별칭을 쓴다.

```sh
(
  set -eu
  base=/var/lib/libvirt/images/vmotter
  image=noble-server-cloudimg-amd64.img
  url=https://cloud-images.ubuntu.com/noble/current
  workdir=$(mktemp -d)
  cd "$workdir"
  curl -fLO "$url/$image"
  curl -fLO "$url/SHA256SUMS"
  sha256sum --check --ignore-missing SHA256SUMS
  qemu-img info "$image"
  sudo install -d -m 0755 "$base"
  sudo install -d -o "$(id -un)" -g "$(id -gn)" -m 0711 "$base/guests"
  sudo test ! -e "$base/$image"
  sudo install -m 0644 "$image" "$base/$image"
  unlink "$image"
  unlink SHA256SUMS
  cd /
  rmdir "$workdir"
)
```

SSH 계정은 게스트 디렉터리에 쓸 수 있어야 하고 QEMU는 해당 경로를 통과해 원본 이미지를 읽을 수 있어야 한다. 기본 VM의 루트 디스크는 24 GiB, 데이터 디스크는 100 GiB다. 가상 크기이므로 워커별 실제 디스크 사용량이 늘어날 여유를 확보한다.

### 선택 사항 — 워커에서 직접 VM 생성

CLI만 사용할 경우 아래 명령까지 실행하면 된다. 컨트롤러의 작업 이력 밖에서 실제 VM이 생성된다. 첫 VM을 웹에서 관리하려면 이 단계는 건너뛴다.

```sh
vmotter create local-demo --network default \
  --image /var/lib/libvirt/images/vmotter/noble-server-cloudimg-amd64.img \
  --storage /var/lib/libvirt/images/vmotter/guests
vmotter instances
```

**게스트 접속** — 최소 구성의 확인 범위는 부팅과 VM 목록이다. 위 명령은 기본 클라우드 이미지에 로그인 자격 증명을 넣지 않는다. 브라우저 SSH나 관리형 SSH가 필요하면 VM 생성 전에 7단계를 먼저 진행한다.

## 4. 컨트롤러에서 워커 연결

컨트롤러에서 아래 도구를 설치한다. `vmotter@worker-01`은 실제 SSH 접속 대상으로 바꾼다. 한 서버에서도 `your-user@localhost`처럼 SSH 접속이 필요하다. 컨트롤러를 실행할 계정에 키 기반 로그인을 설정하고 첫 연결 때 워커 콘솔에서 확인한 호스트 키 지문과 대조한다.

```sh
sudo apt update
sudo apt install postgresql openssh-client openssl
ssh vmotter@worker-01 /usr/local/bin/vmotter --version
ssh -o BatchMode=yes -o StrictHostKeyChecking=yes vmotter@worker-01 /usr/local/bin/vmotter capacity
mkdir -p "$HOME/.config/vmotter"
cp -n examples/controller.minimal.json "$HOME/.config/vmotter/controller.json"
```

복사한 [최소 설정 파일](../examples/controller.minimal.json)에서 `ssh_target`, `network`를 바꾸고 `binary`, `storage`, 이미지 경로는 **워커의 절대 경로**로 지정한다. 컨트롤러는 시작 시 설정의 워커 이름을 등록하므로 이름을 일관되게 유지한다. 워커를 추가하려면 2~3단계를 반복하고 SSH를 확인한 뒤 `workers`에 항목을 추가하고 컨트롤러를 재시작한다. 같은 이미지는 호스트마다 같은 별칭을 쓴다.

## 5. 컨트롤러 데이터베이스 생성

처음 두 명령은 역할과 DB를 새로 만들 때 한 번만 실행한다. [Ubuntu의 기본 로컬 peer 인증](https://ubuntu.com/server/docs/how-to/databases/install-postgresql/)을 사용하므로 설치와 실행에 같은 일반 계정을 쓴다. VMOtter는 로컬 PostgreSQL Unix 소켓 연결만 허용한다. 소켓 위치가 다르면 경로를 바꾼다.

```sh
sudo -u postgres createuser "$(id -un)"
sudo -u postgres createdb --owner="$(id -un)" vmotter
export VMOTTER_DATABASE_URL="host=/var/run/postgresql dbname=vmotter user=$(id -un)"
```

서버가 시작될 때 필요한 테이블을 생성하고 업데이트한다. 별도 초기화 명령은 필요 없다.

시작 전에 연결을 확인하려면 다음 명령을 실행한다. 설정과 대시보드 진입 파일, PostgreSQL 연결, 각 워커의 SSH 자원 조회와 저장소 여유 공간을 확인한다. 워커가 응답하지 않으면 해당 워커 이름과 점검 항목을 출력하고 실패 코드로 종료한다. 이 명령은 DB를 초기화하거나 VM을 만들지 않는다. 이미지 부팅, DHCP와 외부 접속은 별도로 확인한다.

```sh
target/debug/vmotter doctor --config "$HOME/.config/vmotter/controller.json"
```

## 6. 대시보드 실행

토큰을 한 번 생성해 비밀번호 관리자에 보관하고 실행할 때마다 환경 변수로 불러온다. 웹 비밀번호를 바꾼 뒤에도 토큰은 API 인증에 쓰인다. Git이나 로그에 남기지 않는다. 5단계와 같은 Bash 셸에서 아래 첫 명령으로 만든 값을 저장한 뒤 입력 프롬프트에 붙여 넣는다.

```bash
openssl rand -hex 32
read -rsp 'VMOTTER_ADMIN_TOKEN: ' VMOTTER_ADMIN_TOKEN
echo
export VMOTTER_ADMIN_TOKEN
target/debug/vmotter serve --config "$HOME/.config/vmotter/controller.json"
```

[127.0.0.1:8088](http://127.0.0.1:8088)을 연다. 다른 PC에서는 `ssh -N -L 8088:127.0.0.1:8088 user@controller`로 터널을 열고 같은 주소에 접속한다. 서버는 루프백에만 바인딩한다. 저장소 밖에서 실행한다면 `--dashboard /absolute/path/to/apps/dashboard/dist`도 지정한다.

1. 처음에는 사용자 이름 `admin`과 토큰으로 로그인한다. **설정 → 계정**에서 별도 비밀번호를 설정하면 기존 세션이 만료된다. 초기 비밀번호는 `VMOTTER_ADMIN_PASSWORD_HASH`에 Argon2id 해시로 지정할 수도 있다. DB에 저장된 비밀번호가 우선한다.
2. **KVM 호스트**에서 등록 여부를 확인하고 **노드**에서 최근 가용 자원 수집값을 확인한다. 이름이 등록돼 있어도 SSH 연결은 실패할 수 있다.
   호스트 상세에서는 이 Controller가 설정을 읽은 시각을 확인할 수 있다. 관리자에게는 설정 파일 경로도 표시된다.
3. **인스턴스**에서 생성 화면을 열고 **Small**과 이름 `demo-01`을 선택한다. **작업 이력**에서 결과를 확인하고 선택된 워커에서 `vmotter instances`를 실행한다. 게스트에 접속하려면 생성 전에 7단계를 진행한다.

## 7. 선택 사항 — 게스트 접속과 네트워크

컨트롤러에서 워커로 접속하는 SSH와 VM 내부로 접속하는 SSH는 별개다. 관리형 접속은 [사설 네트워크 안내](guest-network.md)와 [DNS 설정 예시](../examples/controller.json)를 참고한다. 워커의 활성 네트워크에 맞는 사설 DHCP를 구성한다. 컨트롤러는 dnsmasq 임대 파일을 읽고 DNS 출력 디렉터리에 쓸 수 있어야 하며 게스트 IP에 도달할 수 있어야 한다. 관리 화면에서 서브넷을 등록해도 DHCP가 자동으로 시작되지는 않는다.

- **워커** — `cloud-localds`와 `ssh-keygen`을 위해 `cloud-image-utils`, `openssh-client`를 설치한다. cloud-init 지원 이미지를 사용한다.
- **컨트롤러** — `ssh-keygen -t ed25519 -N '' -f "$HOME/.config/vmotter/guest_ca"`로 전용 Ed25519 CA를 만든다. 개인키는 컨트롤러 계정만 읽도록 한다. 최상위 `dns` 설정과 함께 `ssh_user_ca`에 개인키의 절대 경로를 지정하고 재시작한 뒤 새 VM을 생성한다. 기존 게스트는 SSH 설정을 별도로 적용해야 한다.
- **Console** — **SSH 키**에 기기 공개키를 등록하고 VM의 `ubuntu` 계정에 키 인증을 적용한다. 브라우저 SSH와 별도 게스트 계정의 일회용 비밀번호도 지원한다.
- **HTTPS** — 화면을 분리하려면 `dashboard_hosts.console`과 `dashboard_hosts.admin`에 서로 다른 호스트 이름을 지정한다. 프록시에서 지정된 호스트만 허용하고 Host 헤더를 유지한다. 브라우저 SSH에는 WebSocket 업그레이드도 필요하다.

### 공용 SSH 호스트명 라우팅

관리 SSH를 별도 주소 또는 포트로 옮기고 새 세션으로 접속을 확인한다. 공용 TCP 22를 Edge의 전용 IPv4 주소로 연결하고 리전 공개 DNS가 이 진입점을 가리키도록 한다. 기존 TCP 22 전달 규칙과 SSH TLS 설정은 해제한다.

1. Edge 설정에 `"ssh_version_listen": "192.0.2.10:22"`를 추가한다. 예시 주소를 Edge의 실제 로컬 주소로 바꾼다. `systemctl enable --now vmotter-edge-ssh.service vmotter-edge.timer`를 실행한다.
2. 컨트롤러에서 `"ssh_version_addendum": true`를 설정하고 재시작한다. 새 기본 프로젝트 공유망 VM은 공개 호스트명과 활성 임대를 바탕으로 자동 등록된다. 기존 VM은 Console에서 공개 SSH를 활성화한다.
3. Edge 적용 확인 후 OpenSSH 10.0 이상에서 Console 명령을 실행한다. 호스트명은 평문으로 전달된다. 최초 접속 시 VM의 SSH 호스트 키를 확인한다.

```sh
ssh -o VersionAddendum=%h ubuntu@abc.seoul.public.example.com
```

경로 철회나 임대 만료 시 연결이 종료된다. 서비스 재시작 후 다음 정책 적용까지는 접속이 차단된다. 이전 방식으로 복구할 때는 리스너를 중지하고 양쪽 설정과 관리 접속 경로를 복원한다.

### 전용 TCP 전달로 SSH 접속

1. 인입 호스트에서 VMOtter Edge Agent를 실행한다. Edge가 VM의 사설 IPv4와 TCP 22에 도달할 수 있어야 한다.
2. **Admin → 접근 규칙**에서 사용 가능한 공인 IPv4의 TCP 22를 대상 VM의 TCP 22에 연결한다. 외부 방화벽과 라우팅도 해당 연결을 허용해야 한다. Edge 적용 상태와 VM의 활성 DHCP 임대를 확인한다.
3. **Admin → 도메인**에서 Cloudflare DNS를 설정하면 Controller가 VM 전용 DNS-only A 레코드를 게시한다. 생성된 호스트 이름을 사용해 접속한다.

```sh
ssh ubuntu@a1b2c3d4e5f6g7h8.seoul.public.example.com
```

한 공인 IPv4의 같은 TCP 포트는 VM 한 대에 연결된다. 공인 IPv4를 여러 VM이
공유하는 경우에는 VM별 외부 포트를 배정한다. 예를 들어 Edge에서
`ssh.example.com`의 TCP 2201을 VM에 전달한다면 다음과 같이 접속한다.

```sh
ssh -p 2201 ubuntu@ssh.example.com
```

리전 와일드카드는 리전 주소를 가리킨다. VM별 기본 포트 접속은 적용된
TCP 22 규칙과 그 VM의 전용 A 레코드를 사용한다. **내부 전용** VM에는
공개 SSH 규칙을 연결할 수 없다.


## 8. 관리형 VKS 노드

**VKS → 클러스터**에서 클러스터를 선택하고 **노드**를 연다. 운영 권한이 있는
사용자는 준비된 클러스터에 서브넷, 호환되는 이미지와 사양, 수량을 선택해 노드를
추가한다. VMOtter가 배치와 교체를 관리한다. 준비 중인 노드도 목록에 표시된다.
현재 클러스터 세대의 관측이 없거나 마지막 관측이 90초 이상 지났으면 준비 여부를
확인할 수 없다고 표시한다.

CLI에서 `CONSOLE`은 콘솔의 HTTPS 주소, `USERNAME`은 로그인 이름,
`CLUSTER`는 목록에서 확인한 클러스터 UUID다. 비밀번호는 실행 후 입력한다.

```sh
vmotter vks --console "$CONSOLE" --username "$USERNAME" list
vmotter vks --console "$CONSOLE" --username "$USERNAME" nodes "$CLUSTER"
vmotter vks --console "$CONSOLE" --username "$USERNAME" node-options "$CLUSTER"
```

- `add-nodes`에는 `node-options`에서 확인한 서브넷, 릴리스, 템플릿과 버전을 사용한다.
  응답을 받지 못해 다시 요청할 때는 요청 UUID와 입력값을 그대로 유지한다.
- `update-nodes`를 실행하기 전에 `nodes`로 교체 대상을 모두 확인한다. 함께 표시된
  노드 ID 전체와 구성 버전을 전달한다. 구성이 바뀌면 다시 조회한다.
- `remove-node`에는 대상 노드 한 대의 UUID를 전달한다. 가동 중인 노드에서
  워크로드를 내리고 로컬 디스크를 삭제하므로 먼저 워크로드와 데이터의 이전 가능
  여부를 점검한다. 정리와 네트워크 경로 철회가 확인될 때까지 주소는 예약 상태로 남는다.

### 기존 공유 클러스터 현황 수집

VM만 실행한다면 클러스터 설정은 생략한다. 기존 공유 클러스터의 별도 현황은
`worker_cluster`, 추가 관측 대상은 `admin_clusters`에 설정한다. 추가 항목의 ID는
`default`를 제외한 고유 DNS 레이블을 쓴다. 각 항목에 `kubectl`과 `kubeconfig`의
절대 경로, `node_pool`, `join.admission_command`가 필요하다. 컨트롤러는 이 명령에
`overview`를 인자로 전달하고 JSON 출력을 읽는다.
[클러스터 설정](../crates/vmotter-control/src/vks/worker_cluster.rs)과
[보고서 검증 코드](../crates/vmotter-control/src/web/admin_fleet.rs),
[공유 클러스터 접근](../examples/kubernetes-project/README.md)을 참고한다.

`worker_template_release`에 `worker_releases`의 릴리스 ID를 지정하면 최초 템플릿의
이미지를 선택할 수 있다. 기존 템플릿과 배포된 노드는 현재 릴리스를 유지한다.

## 문제 해결과 업데이트

| 증상 | 확인할 사항 |
| --- | --- |
| 대시보드 시작 실패 | `dist/index.html`, DB 소켓과 역할, 토큰(공백 없는 출력 가능 ASCII 32자 이상), 설정의 절대 경로를 확인한다. |
| 배치 가능한 워커가 없음 | 컨트롤러 계정에서 SSH 배치 접속을 다시 확인한다. 템플릿의 이미지 별칭, 활성 네트워크, 가용 CPU와 메모리를 확인한다. 중지한 VM도 vCPU 할당량에 포함된다. |
| VM은 실행되지만 SSH 접속 불가 | 게스트의 cloud-init 설정, 활성 임대, SSH 자격 증명과 라우팅을 확인한다. 공개 접속은 Edge 상태와 VM 전용 DNS 레코드도 확인한다. |
| CPU 할당량이 설정과 다름 | **노드**에서 저장한 값이 워커의 `cpu_allocation_percent`보다 우선한다. 기본값은 100%다. |

업데이트 전 PostgreSQL, 설정, 키, 원본 이미지를 포함한 VM 저장소를 백업한다. 바이너리와 대시보드를 다시 빌드하고 워커를 업데이트한다. 기존 DB와 인증 설정으로 컨트롤러를 재시작하고 가용 자원과 기존 VM을 확인한다.

### 설치 현황

Admin 모니터에서 물리 서버에 등록된 Master, Edge, Node를 확인할 수 있습니다. 등록 수, 설치 확인 수, 최근 응답 수를 따로 표시합니다. 여러 역할을 실행하는 장비도 물리 서버 수에는 한 대로 집계합니다.

역할별 관측을 저장하려면 사이트 등록을 미리 확인한 뒤 `--apply`로 바인딩 파일을 생성합니다.

```sh
vmotter register-site --config controller.json --inventory site.json --role-bindings installation-roles.json
vmotter register-site --config controller.json --inventory site.json --role-bindings installation-roles.json --apply
```

Master에 `VMOTTER_ROLE_BINDINGS_FILE`로 생성된 파일 경로를 지정하고 서비스를 재시작합니다. 한 장비가 Edge 토큰을 전용으로 사용할 때는 파일 생성 명령에 `--dedicated-edge <물리-서버-UUID>`를 추가합니다. 장비를 재설치한 경우 `--rotate-binding <물리-서버-UUID>`와 `--apply`로 이전 관측 정보를 초기화합니다. 서비스 재시작만으로는 설치 세대가 바뀌지 않습니다.
