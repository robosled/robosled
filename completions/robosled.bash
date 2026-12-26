# bash completion for robosled. Source it from ~/.bashrc, or copy it into a directory
# bash-completion loads, such as ~/.local/share/bash-completion/completions/robosled. It runs on
# bash 3.2, macOS's own, so it splits compgen's words itself: none holds a space.
# shellcheck disable=SC2207

_robosled() {
	local cur=${COMP_WORDS[COMP_CWORD]} prev=${COMP_WORDS[COMP_CWORD - 1]} cmd=${COMP_WORDS[1]-} i opts
	# bash splits --name=value at the =.
	if [[ $cur == = ]]; then
		cur=
	elif [[ $prev == = ]]; then
		prev=${COMP_WORDS[COMP_CWORD - 2]}
	fi
	if ((COMP_CWORD == 1)); then
		opts='run status cancel start move quiet no-stop trim stop watch memory setup doctor stats report version'
		COMPREPLY=($(compgen -W "$opts" -- "$cur"))
		return
	fi
	# After run's --, the command it runs completes as itself.
	if [[ $cmd == run ]]; then
		for ((i = 2; i < COMP_CWORD; i++)); do
			[[ ${COMP_WORDS[i]} == -- ]] || continue
			if declare -F _command_offset >/dev/null; then
				_command_offset $((i + 1))
			elif ((COMP_CWORD == i + 1)); then
				COMPREPLY=($(compgen -c -- "$cur"))
			fi
			return
		done
	fi
	case $prev in
	--restart) opts='yes no' ;;
	--on-timeout) opts='run fail' ;;
	--where) opts='local auto' ;;
	--mem | --label | --needs-env | --timeout | --to | --days | --before | --after) return ;;
	*)
		case $cmd in
		run) opts='--restart --mem --label --timeout --on-timeout --no-wait --strict --where --needs-env --' ;;
		status) opts='--json --docker' ;;
		cancel) opts='--label' ;;
		move) opts='--label --first --last --before --after' ;;
		quiet | no-stop) opts='--off' ;;
		trim) opts='--to' ;;
		watch) opts='observe enforce config' ;;
		setup) opts='--apply' ;;
		doctor) opts='--clear --reset' ;;
		stats) opts='--label --json --fit' ;;
		report) opts='--days --json' ;;
		*) return ;;
		esac
		;;
	esac
	COMPREPLY=($(compgen -W "$opts" -- "$cur"))
}
complete -o default -F _robosled robosled
